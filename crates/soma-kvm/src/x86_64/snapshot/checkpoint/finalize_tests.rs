use std::{fs::OpenOptions, os::unix::fs::FileExt as _};

use crate::snapshot::{Digest, SPARSE_BLOCK_BYTES, SparseBlockHasher};

use super::super::super::{Artifact, SnapshotError, sparse};
use super::super::files::{CHUNK, CapturedBlock, capture_block};
use super::finalize_artifacts;

#[test]
fn concurrent_finalize_matches_sequential_digests_across_memory_overlay_and_volume() {
    let dir = tempfile::tempdir().unwrap();
    let mem_path = dir.path().join("memory.raw");
    let ovl_path = dir.path().join("overlay.raw");
    let vol_path = dir.path().join("volume.raw");

    let mem_bytes = vec![0x11_u8; 2 * CHUNK];
    let mut ovl_bytes = vec![0_u8; 3 * CHUNK];
    ovl_bytes[SPARSE_BLOCK_BYTES + 17..SPARSE_BLOCK_BYTES + 25].copy_from_slice(b"overlay!");
    ovl_bytes[2 * CHUNK + 512..2 * CHUNK + 520].copy_from_slice(b"ovl-tail");

    let mut vol_bytes = vec![0_u8; 4 * CHUNK];
    vol_bytes[4096..4104].copy_from_slice(b"vol-head");
    vol_bytes[3 * CHUNK + 1024..3 * CHUNK + 1032].copy_from_slice(b"vol-tail");

    std::fs::write(&mem_path, &mem_bytes).unwrap();
    std::fs::write(&ovl_path, &ovl_bytes).unwrap();
    std::fs::write(&vol_path, &vol_bytes).unwrap();

    let mem_file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&mem_path)
        .unwrap();
    let ovl_file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&ovl_path)
        .unwrap();
    let vol_file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&vol_path)
        .unwrap();

    // Both reflinked (post-resume sparse-block hash) and already-hashed (single-pass copy) paths
    // must match canonical SparseBlockHasher bit-for-bit.
    let (ovl_digest, vol_digest) = finalize_artifacts(
        (&mem_file, mem_bytes.len() as u64),
        (
            CapturedBlock::Reflinked {
                size: ovl_bytes.len() as u64,
            },
            Some(&ovl_file),
        ),
        (
            CapturedBlock::Reflinked {
                size: vol_bytes.len() as u64,
            },
            Some(&vol_file),
        ),
    )
    .unwrap();

    assert_eq!(ovl_digest, SparseBlockHasher::of(&ovl_bytes));
    assert_eq!(vol_digest, SparseBlockHasher::of(&vol_bytes));
    assert_eq!(
        ovl_digest,
        sparse::hash_sparse_blocks_file(Artifact::Overlay, &ovl_file, ovl_bytes.len() as u64)
            .unwrap()
    );
    assert_eq!(
        vol_digest,
        sparse::hash_sparse_blocks_file(Artifact::Volume, &vol_file, vol_bytes.len() as u64)
            .unwrap()
    );

    // Mixed Hashed + Reflinked: write-only handle proves Hashed performs zero redundant reads.
    let mem_wo = OpenOptions::new().write(true).open(&mem_path).unwrap();
    let ovl_wo = OpenOptions::new().write(true).open(&ovl_path).unwrap();
    let (ovl_hashed, vol_reflinked) = finalize_artifacts(
        (&mem_wo, mem_bytes.len() as u64),
        (
            CapturedBlock::Hashed {
                digest: ovl_digest,
                size: ovl_bytes.len() as u64,
            },
            Some(&ovl_wo),
        ),
        (
            CapturedBlock::Reflinked {
                size: vol_bytes.len() as u64,
            },
            Some(&vol_file),
        ),
    )
    .unwrap();
    assert_eq!(ovl_hashed, ovl_digest);
    assert_eq!(vol_reflinked, vol_digest);
}

#[test]
fn concurrent_finalize_reports_size_drift_for_every_artifact() {
    let dir = tempfile::tempdir().unwrap();
    let mem = tempfile::tempfile_in(dir.path()).unwrap();
    let ovl = tempfile::tempfile_in(dir.path()).unwrap();
    let vol = tempfile::tempfile_in(dir.path()).unwrap();
    mem.write_all_at(&[1_u8; 4096], 0).unwrap();
    ovl.write_all_at(&[2_u8; 4096], 0).unwrap();
    vol.write_all_at(&[3_u8; 4096], 0).unwrap();

    // Memory size drift fails closed with Memory.
    let err = finalize_artifacts(
        (&mem, 8192),
        (
            CapturedBlock::Hashed {
                digest: Digest::of(b"ovl"),
                size: 4096,
            },
            Some(&ovl),
        ),
        (
            CapturedBlock::Hashed {
                digest: Digest::of(b"vol"),
                size: 4096,
            },
            Some(&vol),
        ),
    )
    .unwrap_err();
    assert_eq!(err, SnapshotError::StagingDigestMismatch(Artifact::Memory));

    // Volume size drift fails closed with Volume.
    let err = finalize_artifacts(
        (&mem, 4096),
        (
            CapturedBlock::Hashed {
                digest: Digest::of(b"ovl"),
                size: 4096,
            },
            Some(&ovl),
        ),
        (CapturedBlock::Reflinked { size: 8192 }, Some(&vol)),
    )
    .unwrap_err();
    assert_eq!(err, SnapshotError::StagingDigestMismatch(Artifact::Volume));
}

#[test]
fn reflink_and_single_pass_copy_produce_identical_digests_on_sparse_block_devices() {
    use crate::virtio::{BlockDevice, BlockRole, FileBackend, TransferShape};

    let size = 3 * CHUNK;
    let mut logical = vec![0_u8; size];
    logical[4096..4112].copy_from_slice(b"extent-block-001");
    logical[2 * CHUNK + 77..2 * CHUNK + 93].copy_from_slice(b"extent-block-002");

    // Aligned source lets FICLONE run when the filesystem supports it (or falls back cleanly).
    let aligned_src = tempfile::tempfile().unwrap();
    aligned_src.write_all_at(&logical, 0).unwrap();
    let mut aligned_dev = BlockDevice::new(
        BlockRole::DurableVolume,
        Box::new(FileBackend::new(aligned_src, false).unwrap()),
        512,
        [0; crate::virtio::BLOCK_SERIAL_LEN],
        TransferShape::Declared,
    )
    .unwrap()
    .into_serving();
    let target_a = tempfile::tempfile().unwrap();
    let cap_a = capture_block(Artifact::Volume, Some(&mut aligned_dev), Some(&target_a)).unwrap();

    // Unaligned tail forces the single-pass sparse copy fallback (skipping FICLONE).
    let unaligned_src = tempfile::tempfile().unwrap();
    let mut raw = logical.clone();
    raw.extend_from_slice(&[0xEE; 17]);
    unaligned_src.write_all_at(&raw, 0).unwrap();
    let mut unaligned_dev = BlockDevice::new(
        BlockRole::DurableVolume,
        Box::new(FileBackend::new(unaligned_src, false).unwrap()),
        512,
        [0; crate::virtio::BLOCK_SERIAL_LEN],
        TransferShape::Declared,
    )
    .unwrap()
    .into_serving();
    let target_b = tempfile::tempfile().unwrap();
    let cap_b = capture_block(Artifact::Volume, Some(&mut unaligned_dev), Some(&target_b)).unwrap();
    assert!(matches!(cap_b, CapturedBlock::Hashed { .. }));

    let mem = tempfile::tempfile().unwrap();
    mem.write_all_at(&[9_u8; 4096], 0).unwrap();
    let (digest_a, digest_b) = finalize_artifacts(
        (&mem, 4096),
        (cap_a, Some(&target_a)),
        (cap_b, Some(&target_b)),
    )
    .unwrap();
    let expected = SparseBlockHasher::of(&logical);
    assert_eq!(digest_a, expected);
    assert_eq!(digest_b, expected);
}
