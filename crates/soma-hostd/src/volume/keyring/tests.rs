//! The keyring's own tests: the host key, the seal, and the destruction.

use std::fs;
use std::path::Path;

use super::*;

fn volume() -> VolumeId {
    VolumeId::new([4; 16]).expect("nonzero")
}

fn keyring(directory: &Path) -> HostKeyring {
    HostKeyring::at(directory.join("volume-master.key"), directory)
}

#[test]
fn the_master_key_is_created_root_only_and_reused_rather_than_replaced() {
    let directory = tempfile::tempdir().expect("temp dir");
    let keys = keyring(directory.path());
    let first = keys.seal(volume()).expect("seals");
    let master = directory.path().join("volume-master.key");
    let metadata = fs::metadata(&master).expect("the host key exists");
    assert_eq!(metadata.len(), KEY_LEN as u64);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(
            metadata.permissions().mode() & 0o777,
            0o600,
            "the host key is readable by its owner alone"
        );
    }

    // A second seal uses the same master key and a fresh data key, so two volumes never
    // share one key even though one host key protects both.
    let second = keys.seal(volume()).expect("seals");
    assert_ne!(first.sealed, second.sealed);
    assert_ne!(first.dek_id, second.dek_id);
    assert_eq!(keys.unseal(&first).expect("unseals").len(), KEY_LEN);
}

/// Hosts hold data keys sealed by earlier builds, so the bytes of the format are pinned here.
/// They were computed with another implementation of RFC 8439.
#[test]
fn a_key_an_earlier_build_sealed_still_opens() {
    let directory = tempfile::tempdir().expect("temp dir");
    let master = directory.path().join("volume-master.key");
    fs::write(&master, [0x42; KEY_LEN]).expect("the host key");
    let keys = keyring(directory.path());
    let mut body = vec![7; NONCE_LEN];
    body.extend_from_slice(&[
        0xd0, 0x6a, 0xf7, 0xa7, 0xa5, 0x34, 0x48, 0x9f, 0x4c, 0x44, 0x6a, 0xa0, 0xa3, 0xb2, 0xda,
        0x30, 0xe1, 0x9f, 0xee, 0x89, 0x9c, 0x00, 0xb9, 0x39, 0x71, 0xbd, 0x5b, 0x47, 0xbf, 0x9c,
        0xa2, 0xb5, 0xb0, 0xef, 0x51, 0xad, 0x18, 0x03, 0x15, 0x56, 0xe0, 0xc9, 0xd5, 0x63, 0x5a,
        0x6e, 0x38, 0xab,
    ]);
    let path = keys.sealed_path(volume());
    fs::create_dir_all(path.parent().expect("a directory")).expect("the key's directory");
    fs::write(&path, body).expect("the sealed key");

    let dek = keys.unseal(&keys.read(volume()).expect("reads"));
    let expected: [u8; KEY_LEN] = std::array::from_fn(|byte| u8::try_from(byte).expect("fits"));
    assert_eq!(dek, Ok(expected));
}

#[test]
fn a_sealed_key_opens_under_its_master_key_and_a_tampered_one_does_not() {
    let directory = tempfile::tempdir().expect("temp dir");
    let keys = keyring(directory.path());
    let sealed = keys.seal(volume()).expect("seals");
    assert!(keys.unseal(&sealed).is_ok());

    let mut tampered = sealed;
    tampered.sealed[0] ^= 0x01;
    assert_eq!(keys.unseal(&tampered), Err(KeyError::Seal));

    // The identity is a digest of the frame, so a changed frame read back under the same name is
    // a different key rather than one that passes as the key it replaced.
    keys.record(volume(), &tampered).expect("records");
    assert_ne!(keys.read(volume()).expect("reads").dek_id, sealed.dek_id);
}

#[test]
fn a_sealed_key_round_trips_through_the_record_root_and_a_destroy_removes_it() {
    let directory = tempfile::tempdir().expect("temp dir");
    let keys = keyring(directory.path());
    let sealed = keys.seal(volume()).expect("seals");
    keys.record(volume(), &sealed).expect("records");
    let stored = keys.read(volume()).expect("reads");
    assert_eq!(stored, sealed);
    assert!(keys.unseal(&stored).is_ok());

    keys.destroy(volume()).expect("destroys");
    assert_eq!(keys.read(volume()), Err(KeyError::Missing));
    let directory_of_key = keys.sealed_path(volume());
    assert!(!directory_of_key.parent().expect("parent").exists());
    // A destroy that is replayed after a lost answer is the state it wanted.
    keys.destroy(volume()).expect("a replay is not an error");
}

#[test]
fn a_master_key_of_the_wrong_length_is_refused_rather_than_used_short() {
    let directory = tempfile::tempdir().expect("temp dir");
    fs::write(directory.path().join("volume-master.key"), b"short").expect("write");
    let keys = keyring(directory.path());
    assert_eq!(
        keys.seal(volume()),
        Err(KeyError::KeyFile("the host key could not be read"))
    );
}

/// A new host key opens nothing, so a missing one must stay visibly missing until it is back.
#[test]
fn an_unseal_never_makes_a_master_key() {
    let directory = tempfile::tempdir().expect("temp dir");
    let keys = keyring(directory.path());
    let sealed = keys.seal(volume()).expect("seals");
    let master = directory.path().join("volume-master.key");
    let away = directory.path().join("away");
    fs::rename(&master, &away).expect("away");

    assert!(matches!(keys.unseal(&sealed), Err(KeyError::KeyFile(_))));
    assert!(!master.exists());
    fs::rename(&away, &master).expect("back");
    keys.unseal(&sealed).expect("the key it was sealed under");
}

/// A second process creates the key between this one's look and its own creation.
#[test]
fn a_master_key_that_cannot_be_named_leaves_no_file_and_never_replaces_another() {
    let directory = tempfile::tempdir().expect("temp dir");
    let file = directory.path().join("volume-master.key");
    fs::write(&file, [7; KEY_LEN]).expect("the other process's key");
    assert_eq!(master::create(&file), Ok([7; KEY_LEN]));
    fs::write(&file, b"").expect("torn by an earlier build");
    assert!(master::create(&file).is_err());
    assert_eq!(fs::read_dir(directory.path()).expect("listed").count(), 1);
}
