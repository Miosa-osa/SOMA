//! What a launch from a checkpoint fails with when the volume store refuses it its disk.

use std::time::Duration;

use super::*;
use crate::backend::kvm::lifecycle::workspace::restart_tests::falls_silent;

/// A clone and a restore that the store refuses for want of room, or because it is busy, were
/// answered as a host that can never serve them.
#[test]
fn a_copy_the_store_refuses_says_whether_the_host_is_full_or_busy() {
    let id = |byte| soma_hostd::InstanceId::new([byte; 16]).expect("instance");
    let operation = |byte| soma_hostd::OperationId::new([byte; 16]).expect("operation");
    let checkpoint = CheckpointVolumeRequest {
        source: id(1),
        destination: id(2),
        checkpoint: operation(3),
        generation: soma_hostd::GenerationId::new([4; 32]).expect("generation"),
        digest: soma_hostd::RequestFingerprint::new([5; 32]).expect("digest"),
    };
    let restore = WorkspaceRestoreRequest {
        checkpoint,
        operation: operation(6),
        volume: VolumeId::new([7; 16]).expect("volume"),
    };
    let directory = tempfile::tempdir().expect("directory");
    for (code, kind) in [
        (FailureCode::Capacity, BackendFailureKind::CapacityExhausted),
        (FailureCode::VolumeBusy, BackendFailureKind::VolumeBusy),
        (FailureCode::Ledger, BackendFailureKind::Unavailable),
    ] {
        let socket = directory.path().join(format!("{}.sock", code as u16));
        falls_silent(&socket, vec![Reply::Failed(code as u16); 2], Duration::ZERO);
        let clone = Request::VolumeCloneCheckpoint(checkpoint);
        let cloned = copied_workspace(socket.clone(), &clone, None, 1);
        assert_eq!(cloned.err(), Some(kind));
        let stage = Request::WorkspaceRestoreStage(restore);
        let staged = copied_workspace(socket, &stage, Some(restore), 1);
        assert_eq!(staged.err(), Some(kind));
    }
}
