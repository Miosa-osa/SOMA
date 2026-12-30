//! What a source may do while its saved disk is copied.

use super::same_disk;
use crate::{GenerationId, InstanceId, VolumeId, VolumeSidecar, VolumeState};

#[test]
fn a_source_that_stops_during_the_copy_is_still_the_same_disk() {
    let before = VolumeSidecar::workspace(
        VolumeId::new([7; 16]).unwrap(),
        InstanceId::new([9; 16]).unwrap(),
        GenerationId::new([3; 32]).unwrap(),
        "tenant-alpha".to_owned(),
        10,
        VolumeState::Attached,
        [5; 16],
        1,
        2,
    );
    let stopped = VolumeSidecar {
        state: VolumeState::Detached,
        last_transition_nanos: 3,
        ..before.clone()
    };
    assert!(same_disk(&before, &stopped));
    let replaced = VolumeSidecar {
        generation: Some(GenerationId::new([4; 32]).unwrap()),
        ..stopped.clone()
    };
    assert!(!same_disk(&before, &replaced));
    let recreated = VolumeSidecar {
        created_at_nanos: 4,
        ..stopped
    };
    assert!(!same_disk(&before, &recreated));
}
