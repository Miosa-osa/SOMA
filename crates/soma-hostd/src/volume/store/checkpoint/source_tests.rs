//! What a source may do while its saved disk is copied.

use super::same_disk;
use crate::{GenerationId, InstanceId, VolumeId, VolumeSidecar, VolumeState};

#[test]
fn a_source_that_stops_during_the_copy_is_still_the_same_disk() {
    let before = VolumeSidecar {
        volume: VolumeId::new([7; 16]).unwrap(),
        instance: InstanceId::new([9; 16]).unwrap(),
        generation: GenerationId::new([3; 32]).unwrap(),
        tenant: "tenant-alpha".to_owned(),
        size_class_gib: 10,
        state: VolumeState::Attached,
        dek_id: [5; 16],
        created_at_nanos: 1,
        last_transition_nanos: 2,
    };
    let stopped = VolumeSidecar {
        state: VolumeState::Detached,
        last_transition_nanos: 3,
        ..before.clone()
    };
    assert!(same_disk(&before, &stopped));
    let replaced = VolumeSidecar {
        generation: GenerationId::new([4; 32]).unwrap(),
        ..stopped.clone()
    };
    assert!(!same_disk(&before, &replaced));
    let recreated = VolumeSidecar {
        created_at_nanos: 4,
        ..stopped
    };
    assert!(!same_disk(&before, &recreated));
}
