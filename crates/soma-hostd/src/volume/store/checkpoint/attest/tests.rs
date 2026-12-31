use std::{
    fs::{self, File, OpenOptions},
    io::Write as _,
    os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _},
    path::Path,
};

use sha2::{Digest as _, Sha256};

use super::{
    FileStamp, VOLUME_ATTESTATION, VolumeAttestation, read_archive_attestation,
    stage_checkpoint_volume, stamps_hold,
};
use crate::volume::store::checkpoint::{BAD_SNAPSHOT, Staging, VOLUME_FILE};

const SPARSE_BLOCK_BYTES: usize = 64 * 1024;
const SPARSE_DOMAIN_PREFIX: &[u8] = b"soma.sparse.sha256.v1\0";

fn sparse_digest(bytes: &[u8]) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(SPARSE_DOMAIN_PREFIX);
    hash.update((bytes.len() as u64).to_le_bytes());
    for (index, block) in bytes.chunks(SPARSE_BLOCK_BYTES).enumerate() {
        if block.iter().any(|&byte| byte != 0) {
            let offset = (index * SPARSE_BLOCK_BYTES) as u64;
            let span = u32::try_from(block.len()).unwrap();
            hash.update(offset.to_le_bytes());
            hash.update(span.to_le_bytes());
            hash.update(block);
        }
    }
    hash.finalize().into()
}

fn write_private(path: &Path, bytes: &[u8]) -> File {
    let mut file = OpenOptions::new()
        .create_new(true)
        .read(true)
        .write(true)
        .mode(0o600)
        .open(path)
        .unwrap();
    file.write_all(bytes).unwrap();
    file.sync_all().unwrap();
    file
}

#[test]
fn volume_attestation_round_trips_and_rejects_damaged_lines() {
    let dir = tempfile::tempdir().unwrap();
    let file = write_private(&dir.path().join("v.raw"), b"hello");
    let stamp = FileStamp::of(&file.metadata().unwrap());
    let digest = [0xab_u8; 32];
    let att = VolumeAttestation::new(digest, stamp);
    let encoded = att.encode();
    assert_eq!(VolumeAttestation::decode(&encoded), Some(att));
    assert_eq!(
        VolumeAttestation::decode(&format!("{encoded}\n")),
        Some(att)
    );
    assert!(att.vouches(stamp, 5, &digest));
    assert!(!att.vouches(stamp, 6, &digest));
    assert!(!att.vouches(stamp, 5, &[0xcd; 32]));
    assert_eq!(VolumeAttestation::decode("short"), None);
    assert_eq!(VolumeAttestation::decode(&format!("{encoded} extra")), None);
}

#[test]
fn read_archive_attestation_enforces_private_permissions() {
    let dir = tempfile::tempdir().unwrap();
    let vol = write_private(&dir.path().join("volume.raw"), b"data");
    let att = VolumeAttestation::new([0x11; 32], FileStamp::of(&vol.metadata().unwrap()));
    let att_path = dir.path().join(VOLUME_ATTESTATION);
    write_private(&att_path, format!("{}\n", att.encode()).as_bytes());
    assert_eq!(read_archive_attestation(dir.path()), Some(att));

    fs::set_permissions(&att_path, fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(read_archive_attestation(dir.path()), None);
}

#[test]
fn stage_checkpoint_volume_records_stage_attestation_only_for_local_attested_checkpoints() {
    let dir = tempfile::tempdir().unwrap();
    let mut bytes = vec![0_u8; 2 * SPARSE_BLOCK_BYTES];
    bytes[4096..4104].copy_from_slice(b"volume!!");
    let digest = sparse_digest(&bytes);
    let source_path = dir.path().join("volume.raw");
    let source = write_private(&source_path, &bytes);
    let source_meta = source.metadata().unwrap();
    let local_attest = VolumeAttestation::new(digest, FileStamp::of(&source_meta));

    // Unattested (cross-host imported) checkpoint verifies in full and writes no stage attestation.
    let unattested_stage = Staging::new(dir.path()).unwrap();
    stage_checkpoint_volume(
        &source,
        &unattested_stage,
        bytes.len() as u64,
        &digest,
        None,
    )
    .unwrap();
    assert_eq!(
        fs::read(unattested_stage.path.join(VOLUME_FILE)).unwrap(),
        bytes
    );
    assert!(!unattested_stage.path.join(VOLUME_ATTESTATION).exists());

    // Tampered unattested checkpoint fails closed with BAD_SNAPSHOT.
    let mut wrong_digest = digest;
    wrong_digest[0] ^= 0xff;
    let bad_stage = Staging::new(dir.path()).unwrap();
    assert_eq!(
        stage_checkpoint_volume(&source, &bad_stage, bytes.len() as u64, &wrong_digest, None,),
        Err(BAD_SNAPSHOT)
    );
    assert!(!bad_stage.path.join(VOLUME_FILE).exists());

    // Locally attested checkpoint stages and, on XFS/ext4, writes a stage volume.attest matching
    // the staged file's own stamp.
    let local_stage = Staging::new(dir.path()).unwrap();
    stage_checkpoint_volume(
        &source,
        &local_stage,
        bytes.len() as u64,
        &digest,
        Some(local_attest),
    )
    .unwrap();
    let staged_file = File::open(local_stage.path.join(VOLUME_FILE)).unwrap();
    assert_eq!(fs::read(local_stage.path.join(VOLUME_FILE)).unwrap(), bytes);
    if stamps_hold(&source) && stamps_hold(&staged_file) {
        let recorded = read_archive_attestation(&local_stage.path).expect("stage volume.attest");
        let staged_meta = staged_file.metadata().unwrap();
        assert!(recorded.vouches(FileStamp::of(&staged_meta), bytes.len() as u64, &digest));
    } else {
        assert!(!local_stage.path.join(VOLUME_ATTESTATION).exists());
    }
}

#[test]
fn tampered_local_source_invalidates_attestation_and_fails_closed() {
    let dir = tempfile::tempdir().unwrap();
    let mut bytes = vec![0_u8; 2 * SPARSE_BLOCK_BYTES];
    bytes[4096..4104].copy_from_slice(b"original");
    let digest = sparse_digest(&bytes);
    let source_path = dir.path().join("volume.raw");
    let source = write_private(&source_path, &bytes);
    let stale_attest = VolumeAttestation::new(digest, FileStamp::of(&source.metadata().unwrap()));

    // Tamper with the saved archive in place (same size, changed ctime and bytes).
    std::thread::sleep(std::time::Duration::from_millis(20));
    OpenOptions::new()
        .write(true)
        .open(&source_path)
        .and_then(|mut f| f.write_all(b"TAMPERED"))
        .unwrap();

    let stage = Staging::new(dir.path()).unwrap();
    assert_eq!(
        stage_checkpoint_volume(
            &File::open(&source_path).unwrap(),
            &stage,
            bytes.len() as u64,
            &digest,
            Some(stale_attest),
        ),
        Err(BAD_SNAPSHOT)
    );
    assert!(!stage.path.join(VOLUME_FILE).exists());
    assert!(!stage.path.join(VOLUME_ATTESTATION).exists());
}

#[test]
fn concurrent_forks_stage_independent_copies_from_one_checkpoint_archive() {
    use std::sync::{Arc, Barrier};

    let dir = tempfile::tempdir().unwrap();
    let mut bytes = vec![0_u8; 2 * SPARSE_BLOCK_BYTES];
    bytes[4096..4104].copy_from_slice(b"fanout!!");
    let digest = sparse_digest(&bytes);
    let source_path = dir.path().join("volume.raw");
    let source = write_private(&source_path, &bytes);
    let attest = VolumeAttestation::new(digest, FileStamp::of(&source.metadata().unwrap()));
    drop(source);

    let forks = 8;
    let barrier = Arc::new(Barrier::new(forks));
    let root = Arc::new(dir.path().to_path_buf());
    let expected = Arc::new(bytes);
    let mut joins = Vec::with_capacity(forks);
    for index in 0..forks {
        let barrier = Arc::clone(&barrier);
        let root = Arc::clone(&root);
        let expected = Arc::clone(&expected);
        let source_path = source_path.clone();
        joins.push(std::thread::spawn(move || {
            barrier.wait();
            let opened = File::open(&source_path).expect("open archive");
            let stage = Staging::new(&root).expect("staging dir");
            stage_checkpoint_volume(
                &opened,
                &stage,
                expected.len() as u64,
                &digest,
                Some(attest),
            )
            .unwrap_or_else(|error| panic!("fork {index} staging failed: {error:?}"));
            assert_eq!(
                fs::read(stage.path.join(VOLUME_FILE)).expect("read staged"),
                *expected
            );
        }));
    }
    for join in joins {
        join.join().expect("fork thread completed");
    }
}
