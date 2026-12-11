use std::os::unix::fs::{FileExt as _, MetadataExt as _};

use crate::snapshot::{Digest, SparseBlockHasher};

use super::super::sparse;
use super::files::{CHUNK, CapturedBlock, finalize_block, seal_state, verify_staged_len};
use super::reflink::is_fallback_errno;
use super::*;

#[test]
fn mounted_volume_capture_flushes_and_finalizes_its_own_bytes() {
    use crate::virtio::{BlockDevice, BlockRole, FileBackend, TransferShape};

    let device_file = tempfile::tempfile().unwrap();
    let mut logical = vec![0; 2 * CHUNK];
    logical[CHUNK + 9..CHUNK + 15].copy_from_slice(b"volume");
    device_file.set_len(logical.len() as u64).unwrap();
    device_file
        .write_all_at(b"volume", (CHUNK + 9) as u64)
        .unwrap();

    let mut volume = BlockDevice::new(
        BlockRole::DurableVolume,
        Box::new(FileBackend::new(device_file, false).unwrap()),
        512,
        [0; crate::virtio::BLOCK_SERIAL_LEN],
        TransferShape::Declared,
    )
    .unwrap()
    .into_serving();
    let target = tempfile::tempfile().unwrap();

    let captured = capture_block(Artifact::Volume, Some(&mut volume), Some(&target)).unwrap();
    let digest = finalize_block(Artifact::Volume, captured, Some(&target)).unwrap();

    assert_eq!(digest, SparseBlockHasher::of(&logical));
    assert_eq!(
        digest,
        sparse::hash_sparse_blocks_file(Artifact::Volume, &target, logical.len() as u64).unwrap()
    );
    let mut recovered = vec![0; logical.len()];
    target.read_exact_at(&mut recovered, 0).unwrap();
    assert_eq!(recovered, logical);
    assert!(target.metadata().unwrap().blocks() * 512 < logical.len() as u64);
}

#[test]
fn volume_capture_refuses_a_target_shared_with_another_artifact() {
    let state = tempfile::tempfile().unwrap();
    let memory = tempfile::tempfile().unwrap();
    let alias = memory.try_clone().unwrap();
    let error = validate_targets(&CheckpointTargets {
        state: &state,
        memory: &memory,
        overlay: None,
        volume: Some(&alias),
    })
    .unwrap_err();
    assert!(matches!(error, SnapshotError::NotQuiescent(_)));
}

#[test]
fn checkpoint_copy_preserves_zero_spans_and_the_exact_trailing_length() {
    let mut logical = vec![0; 3 * CHUNK + 7];
    logical[CHUNK + 9] = 0x41;
    let file = tempfile::tempfile().unwrap();
    let length = u64::try_from(logical.len()).unwrap();
    let digest = copy_image(Artifact::Overlay, &file, length, |offset, span| {
        let offset = usize::try_from(offset).unwrap();
        span.copy_from_slice(&logical[offset..offset + span.len()]);
        Ok(())
    })
    .unwrap();

    let metadata = file.metadata().unwrap();
    assert_eq!(metadata.len(), length);
    assert!(metadata.blocks() * 512 < length / 2);
    assert_eq!(digest, SparseBlockHasher::of(&logical));
    assert_eq!(
        digest,
        sparse::hash_sparse_blocks_file(Artifact::Overlay, &file, length).unwrap()
    );
    let mut recovered = vec![0; logical.len()];
    file.read_exact_at(&mut recovered, 0).unwrap();
    assert_eq!(recovered, logical);
    verify_staged_len(Artifact::Overlay, &file, length).unwrap();
}

#[test]
fn reflink_fallback_errnos_cover_unsupported_filesystems_and_fail_closed_on_io_faults() {
    for errno in [
        libc::EOPNOTSUPP,
        libc::EXDEV,
        libc::EINVAL,
        libc::EISDIR,
        libc::EBADF,
        libc::ENOTTY,
    ] {
        assert!(
            is_fallback_errno(Some(errno)),
            "errno {errno} must fall back to sparse copy"
        );
    }
    for errno in [libc::ENOSPC, libc::EDQUOT, libc::EIO, libc::EPERM] {
        assert!(
            !is_fallback_errno(Some(errno)),
            "errno {errno} must fail closed"
        );
    }
    assert!(!is_fallback_errno(None));
}

#[test]
fn non_sector_aligned_backing_file_falls_back_to_exact_sector_capacity_copy() {
    use crate::virtio::{BlockDevice, BlockRole, FileBackend, TransferShape};

    let capacity = 2 * CHUNK;
    let device_file = tempfile::tempfile().unwrap();
    let mut raw = vec![0_u8; capacity + 13];
    raw[CHUNK + 32..CHUNK + 38].copy_from_slice(b"sector");
    raw[capacity + 12] = 0xAA;
    device_file.write_all_at(&raw, 0).unwrap();

    let mut overlay = BlockDevice::new(
        BlockRole::PrivateOverlay,
        Box::new(FileBackend::new(device_file, false).unwrap()),
        512,
        [0; crate::virtio::BLOCK_SERIAL_LEN],
        TransferShape::Declared,
    )
    .unwrap()
    .into_serving();
    let target = tempfile::tempfile().unwrap();

    let captured = capture_block(Artifact::Overlay, Some(&mut overlay), Some(&target)).unwrap();
    // Because backing length != capacity_sectors * 512, FICLONE must be skipped cleanly.
    assert!(matches!(captured, CapturedBlock::Hashed { size, .. } if size == capacity as u64));
    let digest = finalize_block(Artifact::Overlay, captured, Some(&target)).unwrap();
    assert_eq!(target.metadata().unwrap().len(), capacity as u64);
    assert_eq!(digest, SparseBlockHasher::of(&raw[..capacity]));
}

#[test]
fn finalize_block_hashes_reflinked_post_resume_and_skips_rehash_for_already_hashed_copy() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("block.raw");
    let size = (2 * CHUNK) as u64;
    let mut logical = vec![0_u8; 2 * CHUNK];
    logical[4096..4104].copy_from_slice(b"reflink!");
    logical[CHUNK + 512..CHUNK + 520].copy_from_slice(b"post-res");
    std::fs::write(&path, &logical).unwrap();

    // Post-resume hashing path for a CoW-reflinked file matches SparseBlockHasher identically.
    let rw = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)
        .unwrap();
    let expected = SparseBlockHasher::of(&logical);
    let reflinked = finalize_block(
        Artifact::Overlay,
        CapturedBlock::Reflinked { size },
        Some(&rw),
    )
    .unwrap();
    assert_eq!(reflinked, expected);
    assert_eq!(
        reflinked,
        sparse::hash_sparse_blocks_file(Artifact::Overlay, &rw, size).unwrap()
    );

    // Already-hashed path must sync and verify length without re-reading the file: a write-only
    // handle cannot be read, so any redundant re-read pass would fail with EBADF.
    let write_only = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
    let hashed = finalize_block(
        Artifact::Overlay,
        CapturedBlock::Hashed {
            digest: expected,
            size,
        },
        Some(&write_only),
    )
    .unwrap();
    assert_eq!(hashed, expected);

    // Apparent length drift is still rejected fail-closed.
    let err = verify_staged_len(Artifact::Overlay, &write_only, size + 512).unwrap_err();
    assert_eq!(err, SnapshotError::StagingDigestMismatch(Artifact::Overlay));
}

#[test]
fn cow_reflink_or_fallback_isolates_snapshot_from_post_resume_source_writes() {
    use crate::virtio::{BlockDevice, BlockRole, FileBackend, TransferShape};

    let size = 4 * CHUNK;
    let source = tempfile::tempfile().unwrap();
    let writer = source.try_clone().unwrap();
    let mut logical = vec![0_u8; size];
    logical[4096..4112].copy_from_slice(b"before-resume-01");
    logical[2 * CHUNK + 128..2 * CHUNK + 144].copy_from_slice(b"before-resume-02");
    source.write_all_at(&logical, 0).unwrap();

    let mut volume = BlockDevice::new(
        BlockRole::DurableVolume,
        Box::new(FileBackend::new(source, false).unwrap()),
        512,
        [0; crate::virtio::BLOCK_SERIAL_LEN],
        TransferShape::Declared,
    )
    .unwrap()
    .into_serving();
    let target = tempfile::tempfile().unwrap();

    let captured = capture_block(Artifact::Volume, Some(&mut volume), Some(&target)).unwrap();
    if std::env::var_os("SOMA_TEST_EXPECT_REFLINK").is_some() {
        assert_eq!(
            captured,
            CapturedBlock::Reflinked { size: size as u64 },
            "expected FICLONE reflink fast path"
        );
    }
    if std::env::var_os("SOMA_TEST_EXPECT_FALLBACK").is_some() {
        assert!(
            matches!(captured, CapturedBlock::Hashed { size: s, .. } if s == size as u64),
            "expected sparse-copy fallback path"
        );
    }
    // Simulate guest disk writes after `sandbox.resume()` while `finalize_block` runs.
    writer.write_all_at(b"AFTER-RESUME-DIRTY", 4096).unwrap();
    writer
        .write_all_at(b"AFTER-RESUME-DIRTY", (2 * CHUNK + 128) as u64)
        .unwrap();
    writer.sync_data().unwrap();

    let digest = finalize_block(Artifact::Volume, captured, Some(&target)).unwrap();
    assert_eq!(digest, SparseBlockHasher::of(&logical));
    let mut recovered = vec![0_u8; size];
    target.read_exact_at(&mut recovered, 0).unwrap();
    assert_eq!(recovered, logical);
}

#[test]
fn seal_state_writes_syncs_and_verifies_manifest_bytes() {
    let state = tempfile::tempfile().unwrap();
    let payload = b"SOMACKP-test-manifest-bytes";
    seal_state(&state, payload).unwrap();
    assert_eq!(state.metadata().unwrap().len(), payload.len() as u64);
    let mut read_back = vec![0_u8; payload.len()];
    state.read_exact_at(&mut read_back, 0).unwrap();
    assert_eq!(Digest::of(&read_back), Digest::of(payload));
}
