use std::{
    fs::File,
    io::{Seek as _, SeekFrom, Write as _},
    time::Duration,
};

use super::verify_block;
use crate::{
    snapshot::{
        ArtifactAttestation, Digest, FileStamp, SparseBlockHasher, device_state::BlockState,
    },
    virtio::Slot,
    x86_64::{Artifact, SnapshotError, attest_sealed},
};

const BLOCK_BYTES: usize = 128 * 1024;

fn file_with(bytes: &[u8]) -> File {
    let mut file = tempfile::tempfile().expect("scratch file");
    file.write_all(bytes).expect("write");
    file
}

fn stamp(file: &File) -> FileStamp {
    FileStamp::of(&file.metadata().expect("stat"))
}

fn volume_state(bytes: &[u8], sparse: bool) -> BlockState {
    let image_digest = if sparse {
        SparseBlockHasher::of(bytes)
    } else {
        Digest::of(bytes)
    };
    BlockState {
        capacity_sectors: (bytes.len() as u64) / 512,
        block_size: 512,
        image_digest,
    }
}

#[test]
fn attested_local_volume_skips_full_hash_while_unattested_enforces_full_verification() {
    for sparse in [false, true] {
        let captured = vec![0x42_u8; BLOCK_BYTES];
        // Deliberately write different bytes of the same length: only a skipped read can pass,
        // while an unattested call must hash in full and reject the mismatch.
        let mut file = file_with(&vec![0x99_u8; BLOCK_BYTES]);
        let record = volume_state(&captured, sparse);
        let attestation = ArtifactAttestation::new(record.image_digest, stamp(&file));

        verify_block(
            Slot::Volume,
            Artifact::Volume,
            record,
            &mut file,
            Some(attestation),
            sparse,
        )
        .expect("matching broker attestation skips volume hash");

        // Cross-host / unattested (`None`) must enforce full verification and fail on mismatch.
        let err = verify_block(
            Slot::Volume,
            Artifact::Volume,
            record,
            &mut file,
            None,
            sparse,
        )
        .unwrap_err();
        assert_eq!(err, SnapshotError::StagingDigestMismatch(Artifact::Volume));

        // Genuine unattested volume with matching bytes passes full verification.
        let mut genuine = file_with(&captured);
        verify_block(
            Slot::Volume,
            Artifact::Volume,
            record,
            &mut genuine,
            None,
            sparse,
        )
        .expect("genuine unattested volume passes full hash");
    }
}

#[test]
fn tampered_volume_after_attestation_falls_back_to_full_hash_and_fails() {
    for sparse in [false, true] {
        let captured = vec![0x55_u8; BLOCK_BYTES];
        let mut file = file_with(&captured);
        let record = volume_state(&captured, sparse);
        let attestation = attest_sealed(Artifact::Volume, &file, record.image_digest)
            .expect("attest")
            .expect("settled attestation");

        // Untampered attested volume succeeds.
        verify_block(
            Slot::Volume,
            Artifact::Volume,
            record,
            &mut file,
            Some(attestation),
            sparse,
        )
        .expect("attested volume");

        // An in-place write preserves size, so only the kernel ctime detects tampering.
        std::thread::sleep(Duration::from_millis(20));
        file.seek(SeekFrom::Start(4096)).expect("seek");
        file.write_all(&[0xAA]).expect("tamper");
        assert_ne!(stamp(&file), attestation.stamp());

        let err = verify_block(
            Slot::Volume,
            Artifact::Volume,
            record,
            &mut file,
            Some(attestation),
            sparse,
        )
        .unwrap_err();
        assert_eq!(err, SnapshotError::StagingDigestMismatch(Artifact::Volume));
    }
}

#[test]
fn mismatched_digest_or_size_attestation_falls_back_and_rejects_bad_volume() {
    let captured = vec![0x33_u8; BLOCK_BYTES];
    let record = volume_state(&captured, true);

    // Attestation for another digest must not skip verification: bad bytes are rejected,
    // genuine bytes still succeed after hashing.
    let mut bad = file_with(&vec![0x11_u8; BLOCK_BYTES]);
    let wrong_digest = ArtifactAttestation::new(Digest::of(b"other"), stamp(&bad));
    assert_eq!(
        verify_block(
            Slot::Volume,
            Artifact::Volume,
            record,
            &mut bad,
            Some(wrong_digest),
            true,
        ),
        Err(SnapshotError::StagingDigestMismatch(Artifact::Volume))
    );

    let mut good = file_with(&captured);
    let wrong_digest_good = ArtifactAttestation::new(Digest::of(b"other"), stamp(&good));
    verify_block(
        Slot::Volume,
        Artifact::Volume,
        record,
        &mut good,
        Some(wrong_digest_good),
        true,
    )
    .expect("stale digest falls back to full hash of valid volume");

    // Size mismatch always fails closed before trusting any attestation.
    let mut wrong_len = file_with(&vec![0x33_u8; BLOCK_BYTES + 4096]);
    let bad_len_att = ArtifactAttestation::new(record.image_digest, stamp(&wrong_len));
    assert_eq!(
        verify_block(
            Slot::Volume,
            Artifact::Volume,
            record,
            &mut wrong_len,
            Some(bad_len_att),
            true,
        ),
        Err(SnapshotError::DeviceStateNotCanonical(Slot::Volume))
    );
}
