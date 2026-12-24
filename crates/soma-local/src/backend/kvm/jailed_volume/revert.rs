//! Undoes what a same-Instance restore nobody was answered for left in the volume store.

use std::path::{Path, PathBuf};

use soma::BackendFailureKind;
use soma_hostd::{FailureCode, Reply, Request, client::HostClient};

use super::{volume_checkpoint, workspace_request};

/// Whether the checkpoint a restore names can be opened, in the words of the launch.
pub(in crate::backend) fn check(
    instance: &soma::InstanceId,
    checkpoint: &soma::OperationId,
    generation: &soma::GenerationId,
) -> Result<(), BackendFailureKind> {
    super::super::checkpoint::restore_artifacts(instance, generation, checkpoint)
        .map(|_| ())
        .map_err(super::super::checkpoint::refused)
}

pub(in crate::backend) fn reconcile(
    instance: &soma::InstanceId,
    operation: &soma::OperationId,
    checkpoint: &soma::OperationId,
    generation: &soma::GenerationId,
) -> Result<(), BackendFailureKind> {
    let unavailable = BackendFailureKind::Unavailable;
    let artifacts =
        match super::super::checkpoint::restore_artifacts(instance, generation, checkpoint) {
            Ok(artifacts) => artifacts,
            // The checkpoint is gone, not what an earlier attempt staged from it.
            Err(crate::CheckpointFailure::Unsupported | crate::CheckpointFailure::NotFound) => {
                return settle(instance, operation);
            }
            Err(_) => return Err(unavailable),
        };
    let Some(receipt) = artifacts
        .volume
        .filter(|receipt| receipt.volume_id.is_some())
    else {
        // Legacy and ephemeral checkpoints never stage a same-instance workspace.
        return Ok(());
    };
    let binding = volume_checkpoint(instance, instance, checkpoint, generation, &receipt)?;
    let request =
        Request::WorkspaceRestoreReconcile(workspace_request(binding, operation, &receipt)?);
    let socket =
        PathBuf::from(std::env::var_os(super::super::runtime::SOCKET_VARIABLE).ok_or(unavailable)?);
    reverted(&socket, &request)
}

/// Reverts what an unanswered restore left in the volume store, without its checkpoint.
///
/// A host with no volume store has staged nothing.
///
/// # Errors
/// Returns `VolumeBusy` when the same call may succeed later: nobody answered, the daemon was busy,
/// its root is off the data mount, or it could not read or write, for want of room or of
/// descriptors as well as over damaged files. An operator ends a damage that stays by moving the
/// restore's directory out of the volume, as ADR 0063 says; the operation named in the log is in
/// that directory's name. Every other answer is one the store would repeat, also that of a daemon
/// that does not know the request.
pub(in crate::backend) fn settle(
    instance: &soma::InstanceId,
    operation: &soma::OperationId,
) -> Result<(), BackendFailureKind> {
    let Some(socket) = std::env::var_os(super::super::runtime::SOCKET_VARIABLE) else {
        return Ok(());
    };
    settle_at(&PathBuf::from(socket), instance, operation).inspect_err(|kind| {
        eprintln!(
            "soma: what the unfinished start {} of {} left on its volume was not reverted: {kind:?}",
            operation.as_str(),
            instance.as_str()
        );
    })
}

pub(super) fn settle_at(
    socket: &Path,
    instance: &soma::InstanceId,
    operation: &soma::OperationId,
) -> Result<(), BackendFailureKind> {
    let rejected = BackendFailureKind::WorkloadRejected;
    let request = Request::WorkspaceRestoreSettle {
        instance: soma_hostd::InstanceId::from_hex(instance.as_str()).map_err(|_| rejected)?,
        operation: soma_hostd::OperationId::from_hex(operation.as_str()).map_err(|_| rejected)?,
    };
    reverted(socket, &request)
}

/// Tells the volume store that a restore was recorded, so that the disk it replaced may go.
///
/// A store that does not hear of it keeps that disk, so a failure is only logged.
pub(in crate::backend) fn recorded(
    instance: &soma::InstanceId,
    operation: &soma::OperationId,
    checkpoint: &soma::OperationId,
    generation: &soma::GenerationId,
) {
    let mounted = super::super::checkpoint::restore_artifacts(instance, generation, checkpoint)
        .is_ok_and(|artifacts| {
            let volume = artifacts.volume;
            volume.is_some_and(|receipt| receipt.volume_id.is_some())
        });
    let Some(socket) = std::env::var_os(super::super::runtime::SOCKET_VARIABLE) else {
        return;
    };
    if mounted && recorded_at(Path::new(&socket), instance, operation).is_err() {
        eprintln!(
            "soma: the disk a restore of {} replaced is kept: the volume store was not told that \
             the restore was answered",
            instance.as_str()
        );
    }
}

pub(super) fn recorded_at(
    socket: &Path,
    instance: &soma::InstanceId,
    operation: &soma::OperationId,
) -> Result<(), BackendFailureKind> {
    let rejected = BackendFailureKind::WorkloadRejected;
    let request = Request::WorkspaceRestoreAnswered {
        instance: soma_hostd::InstanceId::from_hex(instance.as_str()).map_err(|_| rejected)?,
        operation: soma_hostd::OperationId::from_hex(operation.as_str()).map_err(|_| rejected)?,
    };
    reverted(socket, &request)
}

/// Sends one request the store may be sent twice, and once more when nobody answered.
fn reverted(socket: &Path, request: &Request) -> Result<(), BackendFailureKind> {
    let ask = || HostClient::connect(socket).and_then(|client| client.call(request));
    match ask().or_else(|_| ask()) {
        Ok(Reply::Released { complete: true }) => Ok(()),
        Ok(Reply::Failed(code)) => Err(match FailureCode::from_wire(code) {
            Some(
                FailureCode::VolumeBusy
                | FailureCode::VolumeEncryption
                | FailureCode::Overloaded
                | FailureCode::Ledger,
            ) => BackendFailureKind::VolumeBusy,
            _ => BackendFailureKind::Unavailable,
        }),
        Ok(_) => Err(BackendFailureKind::Unavailable),
        Err(_) => Err(BackendFailureKind::VolumeBusy),
    }
}
