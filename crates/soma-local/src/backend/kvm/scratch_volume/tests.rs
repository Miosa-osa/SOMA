use std::os::unix::fs::PermissionsExt as _;

use soma::InstanceId;

use super::{
    Guard, LaunchExtras, clone_or_copy_to, copy_to, create_empty, current, exists, path, remove,
    resolve,
};
use crate::backend::kvm::lifecycle::LaunchTuning;

/// A launch keeps the scratch disk it names, which is how a restart names its own, and no
/// other launch finds one a stopped host left.
#[test]
fn only_the_launch_that_names_the_scratch_disk_keeps_what_is_on_it() {
    let id = InstanceId::new("d4".repeat(16)).expect("id");
    let file = path(&id);
    std::fs::create_dir_all(file.parent().expect("parent")).expect("dir");
    let binding = |enabled| soma_generation::generation_manifest::PersistenceBinding {
        enabled,
        size_class_gib: 1,
        ..Default::default()
    };
    let launch = |volume| LaunchExtras {
        volume,
        windowed: false,
        checkpoint: None,
        resume: None,
        tuning: LaunchTuning::default(),
    };

    std::fs::write(&file, b"saved").expect("scratch disk");
    let own = current(&id).expect("name");
    let (volume, guard) =
        resolve(&launch(Some(own.clone())), &id, &binding(true)).expect("its own disk");
    assert_eq!(volume, Some(own));
    assert_eq!(std::fs::read(&file).expect("kept"), b"saved");
    drop(guard);
    assert!(!exists(&id), "a launch that failed leaves none");

    let durable = soma::VolumeAttachment::new([7; 16], "/volumes/seven");
    for (named, enabled) in [(Some(durable), true), (None, false)] {
        std::fs::write(&file, b"stale").expect("stale disk");
        let (volume, _guard) =
            resolve(&launch(named.clone()), &id, &binding(enabled)).expect("resolved");
        assert_eq!(volume, named);
        assert!(!exists(&id), "the machine does not stand on it");
    }
}

/// It was answered as a host that can never serve the restore, which is not retried.
#[test]
fn a_copy_that_runs_out_of_room_says_that_the_host_is_full() {
    let mut saved = tempfile::tempfile().expect("a saved disk");
    std::io::Write::write_all(&mut saved, &[7; 4096]).expect("written");
    assert_eq!(
        copy_to(&mut saved, std::path::Path::new("/dev/full")),
        Err(soma::BackendFailureKind::CapacityExhausted)
    );
    assert_eq!(
        copy_to(&mut saved, std::path::Path::new("/dev/null/disk")),
        Err(soma::BackendFailureKind::Unavailable)
    );
}

/// Every launch was given a disk of its whole size class, however little was left to write to.
#[test]
fn a_root_below_its_reserve_gives_no_scratch_disk() {
    let root = tempfile::tempdir().expect("root");
    let disk = root.path().join("scratch-volumes").join("one.img");
    create_empty(&disk, 1, 0).expect("a root with room");
    assert_eq!(std::fs::metadata(&disk).expect("made").len(), 1 << 30);
    let mode = std::fs::metadata(disk.parent().expect("dir"))
        .expect("dir meta")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o700, "scratch-volumes directory must stay private");
    assert_eq!(
        create_empty(&disk, 1, u64::MAX),
        Err(soma::BackendFailureKind::CapacityExhausted)
    );
    assert!(!disk.exists(), "nothing is left on the full root");
}

#[test]
fn clone_or_copy_materializes_private_fresh_inode() {
    let root = tempfile::tempdir().expect("root");
    let mut saved = tempfile::tempfile().expect("saved");
    let payload = vec![0x5a_u8; 8192];
    std::io::Write::write_all(&mut saved, &payload).expect("write");
    let dest = root.path().join("restored.img");
    clone_or_copy_to(&mut saved, &dest, payload.len() as u64).expect("materialize");
    assert_eq!(std::fs::read(&dest).expect("read"), payload);
    let mode = std::fs::metadata(&dest).expect("meta").permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
}

#[test]
fn guard_removes_scratch_disk_on_failed_launch_and_keeps_it_when_disarmed() {
    let id = InstanceId::new("a1b2c3d4e5f6a7b8c9d0e1f2a3b4c5d6").expect("id");
    let file = path(&id);
    if let Some(parent) = file.parent() {
        std::fs::create_dir_all(parent).expect("dir");
    }
    assert!(!exists(&id));
    std::fs::write(&file, b"scratch").expect("create");
    assert!(exists(&id));
    {
        let _guard = Guard {
            instance: &id,
            armed: true,
        };
    }
    assert!(
        !exists(&id),
        "dropping an armed guard must remove the scratch disk"
    );

    std::fs::write(&file, b"scratch").expect("recreate");
    {
        let mut guard = Guard {
            instance: &id,
            armed: true,
        };
        guard.disarm();
    }
    assert!(
        exists(&id),
        "a disarmed guard hands ownership to the live machine"
    );
    remove(&id);
    assert!(!exists(&id));
}
