//! What a launch without a jail refuses before it builds a machine.

use std::{ffi::OsStr, fs::File};

use soma::{BackendFailureKind, InstanceId, MachineShape, OperationId, VolumeAttachment};

use crate::backend::kvm::{
    KvmBackend, Role,
    lifecycle::{LaunchExtras, LaunchTuning},
    prepared::PreparedGeneration,
};

/// A cold boot opened the disk by its path and took no lock, so it ran on a volume that another
/// machine was writing, and the store could give it away while it ran.
#[test]
fn a_cold_boot_is_refused_a_volume_that_another_machine_holds() {
    let directory = tempfile::tempdir().expect("directory");
    let path = directory.path().join("volume.img");
    let held = File::create(&path).expect("volume");
    held.set_len(1 << 30).expect("sized");
    let launch = |digit: &str| {
        let mut backend = KvmBackend::owned_as(Role::MachineHost, None, Some(OsStr::new("off")))
            .expect("a backend that registers nothing");
        backend.jail = None;
        backend
            .launch_resident(
                &OperationId::new(digit.repeat(32)).expect("operation"),
                &InstanceId::new("d4".repeat(16)).expect("instance"),
                &PreparedGeneration::unopenable_with_a_volume(),
                &MachineShape::new(1, 128, 256).expect("shape"),
                LaunchExtras {
                    volume: Some(VolumeAttachment::new([7; 16], &path)),
                    windowed: false,
                    checkpoint: None,
                    resume: None,
                    tuning: LaunchTuning::default(),
                },
            )
            .map(drop)
            .map_err(|failure| failure.kind())
    };

    held.lock().expect("the other machine");
    assert_eq!(launch("1"), Err(BackendFailureKind::ResourceConflict));

    // Free, it is taken, and the launch goes on to the artifacts, which are not there.
    held.unlock().expect("the other machine ended");
    assert_eq!(launch("2"), Err(BackendFailureKind::Unavailable));
    held.try_lock().expect("a launch that failed let go of it");
}
