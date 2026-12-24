//! The encrypted-root rule: a host that is not on its data mount refuses every attach.

use super::*;

#[test]
fn a_host_without_an_encrypted_data_mount_refuses_to_attach() {
    let directory = tempfile::tempdir().expect("temp dir");
    // The unencrypted constructor is the one a host that holds no tenant data opens, and what it
    // certifies is false: the attach is refused before anything is created.
    let volumes = DirectoryVolumes::open_uncertified(
        &directory.path().join("volumes"),
        &directory.path().join("records"),
        Box::new(CleanRepair),
        false,
    )
    .expect("opens");
    assert_eq!(
        volumes.attach(&attach(1, 1, 1, 10)).err(),
        Some(VolumeError::Encryption(
            "the volume root is not on this host's encrypted data mount"
        ))
    );
}

#[test]
fn the_certifying_constructor_refuses_exactly_the_roots_that_are_not_on_the_data_mount() {
    use crate::volume::placement::{DEFAULT_ENCRYPTED_MOUNT, root_is_encrypted};

    let directory = tempfile::tempdir().expect("temp dir");
    let volumes = DirectoryVolumes::open(
        &directory.path().join("volumes"),
        &directory.path().join("records"),
        Box::new(CleanRepair),
    )
    .expect("opens");
    let certified = root_is_encrypted(directory.path(), DEFAULT_ENCRYPTED_MOUNT)
        .expect("the mount table is readable on a host that runs this store");
    // The rule is about the mount the test's own directory sits on, so the expectation is read
    // from the same place the store reads it rather than hard-coded to this host.
    let outcome = volumes.attach(&attach(1, 1, 1, 10));
    if certified {
        assert!(outcome.is_ok(), "a certified root attaches");
    } else {
        assert!(
            matches!(outcome, Err(VolumeError::Encryption(_))),
            "a root that is not on the data mount is refused"
        );
    }
}

/// A volume root off its data mount is never made: under an unmounted mount point it would be an
/// empty skeleton on the system disk.
#[test]
fn a_store_off_its_data_mount_creates_no_volume_root() {
    let directory = tempfile::tempdir().expect("temp dir");
    let root = directory.path().join("unmounted").join("volumes");
    let volumes = DirectoryVolumes::open_uncertified(
        &root,
        &directory.path().join("records"),
        Box::new(CleanRepair),
        false,
    )
    .expect("opens with no volumes");
    assert!(!root.exists(), "the store made a root off its data mount");
    assert!(volumes.attach(&attach(1, 1, 1, 10)).is_err());
}

/// The data of a volume is still on the disk that is not mounted, so its destroy is refused until
/// the disk is back, and is carried out then.
#[test]
fn a_destroy_off_the_data_mount_is_refused_and_not_answered_as_done() {
    let directory = tempfile::tempdir().expect("temp dir");
    with_repairs(&directory, Box::new(CleanRepair))
        .attach(&attach(1, 9, 1, 10))
        .expect("attaches");
    let unmounted = DirectoryVolumes::open_uncertified(
        &directory.path().join("unmounted"),
        &directory.path().join("records"),
        Box::new(CleanRepair),
        false,
    )
    .expect("opens with no volumes");
    assert!(matches!(
        unmounted.destroy(volume(1), instance(9)),
        Err(VolumeError::Encryption(_))
    ));
    drop(unmounted);

    let volumes = with_repairs(&directory, Box::new(CleanRepair));
    assert!(volumes.inspect(volume(1)).is_ok(), "nothing was erased");
    volumes.destroy(volume(1), instance(9)).expect("destroys");
    assert!(!volumes.directory(volume(1)).exists());
}
