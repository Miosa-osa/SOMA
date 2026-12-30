//! Workspace, pause, resume, checkpoint, resize and egress requests to a hosted worker.

use super::{
    Answer, BackendFailureKind, CONTROL_CEILING, CONTROL_TURN, Call, HostFailure, InstanceId, Path,
    TURN_CEILING, WORKSPACE_CEILING, ask,
};

/// Sends an attachment or detachment for the owning process to serialize.
pub(crate) fn workspace(
    directory: &Path,
    instance: &InstanceId,
    request: &soma_hostd::Request,
) -> Result<soma_hostd::Reply, BackendFailureKind> {
    let request = Call::Workspace {
        instance_id: instance.clone(),
        request: request.encode(),
    };
    match ask(
        directory,
        instance,
        &request,
        CONTROL_TURN,
        WORKSPACE_CEILING,
    ) {
        Ok(Answer::WorkspaceVolume(reply)) => {
            soma_hostd::Reply::decode(&reply).map_err(|_| BackendFailureKind::GuestFailure)
        }
        Ok(Answer::Refused(kind)) => Err(kind.into()),
        Err(HostFailure::Refused(kind)) => Err(kind),
        Ok(_) => Err(BackendFailureKind::GuestFailure),
        Err(HostFailure::Absent) => Err(BackendFailureKind::Unavailable),
    }
}

/// Sends a live portable extra data-volume attach to the owning machine host.
pub(crate) fn attach_extra_volume(
    directory: &Path,
    instance: &InstanceId,
    request: &soma_hostd::DataVolumeStageRequest,
) -> Result<crate::ExtraVolumeSuccess, crate::ExtraVolumeFailure> {
    let call = Call::ExtraVolumeAttach {
        instance_id: instance.clone(),
        request: soma_hostd::Request::DataVolumeStage(request.clone()).encode(),
    };
    match ask(directory, instance, &call, CONTROL_TURN, WORKSPACE_CEILING) {
        Ok(Answer::ExtraVolume(outcome)) => Ok(outcome),
        Ok(Answer::ExtraVolumeRefused(failure)) => Err(failure),
        Err(HostFailure::Absent) => Err(crate::ExtraVolumeFailure::NotFound),
        _ => Err(crate::ExtraVolumeFailure::Unavailable),
    }
}

/// Sends a live portable extra data-volume detach to the owning machine host.
pub(crate) fn detach_extra_volume(
    directory: &Path,
    instance: &InstanceId,
    request: &soma_hostd::DataVolumeSlotRequest,
) -> Result<crate::ExtraVolumeSuccess, crate::ExtraVolumeFailure> {
    let call = Call::ExtraVolumeDetach {
        instance_id: instance.clone(),
        request: soma_hostd::Request::DataVolumeDetach(request.clone()).encode(),
    };
    match ask(directory, instance, &call, CONTROL_TURN, WORKSPACE_CEILING) {
        Ok(Answer::ExtraVolume(outcome)) => Ok(outcome),
        Ok(Answer::ExtraVolumeRefused(failure)) => Err(failure),
        Err(HostFailure::Absent) => Err(crate::ExtraVolumeFailure::NotFound),
        _ => Err(crate::ExtraVolumeFailure::Unavailable),
    }
}

/// Asks the owning host to confirm that guest execution is paused.
pub(crate) fn pause(directory: &Path, instance: &InstanceId) -> Result<(), crate::PauseFailure> {
    let call = Call::Pause {
        instance_id: instance.clone(),
    };
    match ask(directory, instance, &call, CONTROL_TURN, CONTROL_CEILING) {
        Ok(Answer::Paused) => Ok(()),
        Ok(Answer::PauseRefused(failure)) => Err(failure),
        Err(HostFailure::Absent) => Err(crate::PauseFailure::NotFound),
        _ => Err(crate::PauseFailure::Unavailable),
    }
}

/// Asks the owning host to confirm that guest execution is resumed.
pub(crate) fn resume(directory: &Path, instance: &InstanceId) -> Result<(), crate::ResumeFailure> {
    let call = Call::Resume {
        instance_id: instance.clone(),
    };
    match ask(directory, instance, &call, CONTROL_TURN, CONTROL_CEILING) {
        Ok(Answer::Resumed) => Ok(()),
        Ok(Answer::ResumeRefused(failure)) => {
            eprintln!("soma: owning host refused resident resume: {failure:?}");
            Err(failure)
        }
        Err(HostFailure::Absent) => Err(crate::ResumeFailure::NotFound),
        Err(HostFailure::Refused(kind)) => {
            eprintln!("soma: resident resume host exchange failed: {kind:?}");
            Err(crate::ResumeFailure::Unavailable)
        }
        Ok(_) => {
            eprintln!("soma: owning host returned an unexpected resume receipt");
            Err(crate::ResumeFailure::Unavailable)
        }
    }
}

/// Asks the owning host to durably checkpoint its running Instance.
pub(crate) fn checkpoint(
    directory: &Path,
    instance: &InstanceId,
    operation: &soma::OperationId,
    flush_millis: Option<u32>,
) -> Result<crate::CheckpointReceipt, crate::CheckpointFailure> {
    let call = Call::Checkpoint {
        instance_id: instance.clone(),
        operation_id: operation.clone(),
        flush_millis,
    };
    let work = super::super::checkpoint::CHECKPOINT_CEILING;
    let ceiling = soma_vmm::sandbox::ceiling::checkpoint(work, flush_millis) + CONTROL_CEILING;
    match ask(directory, instance, &call, TURN_CEILING, ceiling) {
        Ok(Answer::Checkpointed(receipt))
            if &receipt.instance_id == instance && &receipt.checkpoint_id == operation =>
        {
            Ok(receipt)
        }
        Ok(Answer::CheckpointRefused(failure)) => Err(failure),
        Err(HostFailure::Absent) => Err(crate::CheckpointFailure::NotFound),
        _ => Err(crate::CheckpointFailure::Unconfirmed),
    }
}

/// How long the automatic sizing waits for its turn. It reads the machine again when it gives up,
/// so what it asks for is never much older than this.
const AUTOMATIC_TURN: std::time::Duration = std::time::Duration::from_secs(10);

/// Asks the host that holds `instance` to change its CPU and memory live, for a caller or for the
/// `automatic` sizing.
pub(crate) fn resize(
    directory: &Path,
    instance: &InstanceId,
    request: crate::ResizeRequest,
    automatic: bool,
) -> Result<crate::ResizeOutcome, crate::ResizeFailure> {
    let call = Call::Resize {
        instance_id: instance.clone(),
        request,
        automatic,
    };
    let turn = if automatic {
        AUTOMATIC_TURN
    } else {
        CONTROL_TURN
    };
    match ask(directory, instance, &call, turn, CONTROL_CEILING) {
        Ok(Answer::Resized(outcome)) => Ok(outcome),
        Ok(Answer::ResizeRefused(failure)) => Err(failure),
        Err(HostFailure::Absent) => Err(crate::ResizeFailure::NotFound),
        _ => Err(crate::ResizeFailure::Unavailable),
    }
}

/// Asks the host that holds `instance` to open or close its egress.
///
/// A close does not wait for a command the host is running, and a window the caller never closes
/// is shut by the host itself ([`super::window`]).
///
/// Anything that is not the host's own outcome is a failure the caller must read as "the egress
/// may not be what I asked for", including a host that does not know the call.
pub(crate) fn set_egress(
    directory: &Path,
    instance: &InstanceId,
    request: crate::EgressSetRequest,
) -> Result<crate::EgressSetOutcome, crate::EgressSetFailure> {
    let call = Call::SetEgress {
        instance_id: instance.clone(),
        request,
    };
    // A close goes to the host's door, which answers while the host runs a command. A host with
    // no door is one built before it, or one whose machine holds no window: its own socket then
    // answers, behind whatever it is serving.
    let closed = (!request.open)
        .then(|| super::window::knock(directory, instance, &call, CONTROL_CEILING))
        .flatten();
    match closed.unwrap_or_else(|| ask(directory, instance, &call, CONTROL_TURN, CONTROL_CEILING)) {
        Ok(Answer::EgressSet(outcome)) => Ok(outcome),
        Ok(Answer::EgressRefused(failure)) => Err(failure),
        Err(HostFailure::Absent) => Err(crate::EgressSetFailure::NotFound),
        _ => Err(crate::EgressSetFailure::Unavailable),
    }
}
