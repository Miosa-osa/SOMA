//! Opens only the volume the host's volume store already certified for this launch.

use std::{
    fs::{File, OpenOptions},
    num::NonZeroU64,
    os::unix::fs::OpenOptionsExt as _,
    path::PathBuf,
};

use soma::BackendFailureKind;
use soma_hostd::{
    FailureCode, Reply, Request, VolumeId,
    client::HostClient,
    volume::{CheckpointVolumeRequest, VolumeState, WorkspaceRestoreRequest},
};

use super::jailed::Launching;
use crate::CheckpointVolumeReceipt;

pub(super) fn open(
    launch: &Launching<'_>,
    recovery_volume: Option<&soma::VolumeAttachment>,
) -> Result<(Option<File>, Option<NonZeroU64>), BackendFailureKind> {
    let persistence = &launch.prepared.manifest.persistence;
    let volume = match (persistence.enabled, launch.volume, recovery_volume) {
        (false, None, None) => return Ok((None, None)),
        (true, Some(volume), None) if launch.checkpoint.is_none() => volume,
        (true, None, Some(volume)) if launch.checkpoint.is_some() => volume,
        _ => return Err(BackendFailureKind::WorkloadRejected),
    };
    let capacity = NonZeroU64::new(u64::from(persistence.size_class_gib) * 1024 * 1024 * 1024)
        .ok_or(BackendFailureKind::WorkloadRejected)?;
    let file = open_locked(&volume.path, capacity)?;
    Ok((Some(file), Some(capacity)))
}

pub(super) fn open_locked(
    path: &std::path::Path,
    capacity: NonZeroU64,
) -> Result<File, BackendFailureKind> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|_| BackendFailureKind::Unavailable)?;
    let info = file
        .metadata()
        .map_err(|_| BackendFailureKind::Unavailable)?;
    if !info.is_file() || info.len() != capacity.get() {
        return Err(BackendFailureKind::WorkloadRejected);
    }
    // A store operation holds the lock for a moment; a live machine holds it for good (SOMA#234).
    match soma_vmm::sandbox::lock_volume(&file, path, soma_vmm::sandbox::VOLUME_LOCK_WAIT) {
        Ok(()) => Ok(file),
        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
            Err(BackendFailureKind::ResourceConflict)
        }
        Err(_) => Err(BackendFailureKind::Unavailable),
    }
}

pub(super) struct RecoveryWorkspace {
    pub(super) attachment: soma::VolumeAttachment,
    staged: Option<(PathBuf, WorkspaceRestoreRequest)>,
    scratch_cleanup: Option<soma::InstanceId>,
}

impl RecoveryWorkspace {
    pub(super) fn publish(&mut self) -> Result<(), BackendFailureKind> {
        let Some((socket, restore)) = &self.staged else {
            self.scratch_cleanup = None;
            return Ok(());
        };
        let request = Request::WorkspaceRestorePublish(*restore);
        let mut reply = HostClient::connect(socket).and_then(|client| client.call(&request));
        if reply.is_err() {
            reply = HostClient::connect(socket).and_then(|client| client.call(&request));
        }
        match reply {
            Ok(Reply::VolumeAttached { volume, state, .. })
                if volume == restore.volume && state == VolumeState::Attached.code() =>
            {
                self.staged = None;
                self.scratch_cleanup = None;
                Ok(())
            }
            Ok(refused) => Err(refusal(&refused)),
            Err(_) => Err(BackendFailureKind::Unavailable),
        }
    }
}

impl Drop for RecoveryWorkspace {
    fn drop(&mut self) {
        if let Some((socket, restore)) = &self.staged {
            let _ = HostClient::connect(socket)
                .and_then(|client| client.call(&Request::WorkspaceRestoreAbort(*restore)));
        }
        if let Some(instance) = &self.scratch_cleanup {
            super::scratch_volume::remove(instance);
        }
    }
}

pub(super) fn recover(
    launch: &Launching<'_>,
    receipt: &CheckpointVolumeReceipt,
) -> Result<RecoveryWorkspace, BackendFailureKind> {
    let rejected = BackendFailureKind::WorkloadRejected;
    let (source, checkpoint) = launch.checkpoint.ok_or(rejected)?;
    let persistence = &launch.prepared.manifest.persistence;
    if !persistence.enabled || receipt.bytes != u64::from(persistence.size_class_gib) << 30 {
        return Err(rejected);
    }
    if receipt.volume_id.is_none() {
        let attachment = super::scratch_volume::clone_from_checkpoint(
            launch.instance,
            source,
            checkpoint,
            persistence.size_class_gib,
        )?;
        return Ok(RecoveryWorkspace {
            attachment,
            staged: None,
            scratch_cleanup: Some(launch.instance.clone()),
        });
    }
    let unavailable = BackendFailureKind::Unavailable;
    let checkpoint = volume_checkpoint(
        source,
        launch.instance,
        checkpoint,
        &launch.prepared.id,
        receipt,
    )?;
    let restore = if source == launch.instance {
        Some(workspace_request(checkpoint, launch.operation, receipt)?)
    } else {
        None
    };
    let request = restore.map_or(
        Request::VolumeCloneCheckpoint(checkpoint),
        Request::WorkspaceRestoreStage,
    );
    let socket =
        PathBuf::from(std::env::var_os(super::runtime::SOCKET_VARIABLE).ok_or(unavailable)?);
    copied_workspace(socket, &request, restore, persistence.size_class_gib)
}

/// The workspace the store at `socket` copied for `request`, still to be published when it is
/// the replacement `restore` staged.
fn copied_workspace(
    socket: PathBuf,
    request: &Request,
    restore: Option<WorkspaceRestoreRequest>,
    declared_gib: u32,
) -> Result<RecoveryWorkspace, BackendFailureKind> {
    let reply = HostClient::connect(&socket)
        .and_then(|client| client.call(request))
        .map_err(|_| BackendFailureKind::Unavailable)?;
    match reply {
        Reply::VolumeOpened {
            volume,
            size_class_gib,
            path,
            ..
        } if size_class_gib == declared_gib
            && restore.is_none_or(|restore| volume == restore.volume) =>
        {
            Ok(RecoveryWorkspace {
                attachment: soma::VolumeAttachment::new(*volume.as_bytes(), PathBuf::from(path)),
                staged: restore.map(|restore| (socket, restore)),
                scratch_cleanup: None,
            })
        }
        refused => Err(refusal(&refused)),
    }
}

/// What an answer of the store that gave no workspace says about the launch: the host is full, or
/// the store is busy and changed nothing. Every other one is a store that could not serve it.
fn refusal(reply: &Reply) -> BackendFailureKind {
    let Reply::Failed(code) = reply else {
        return BackendFailureKind::Unavailable;
    };
    match FailureCode::from_wire(*code) {
        Some(FailureCode::Capacity) => BackendFailureKind::CapacityExhausted,
        Some(FailureCode::VolumeBusy) => BackendFailureKind::VolumeBusy,
        _ => BackendFailureKind::Unavailable,
    }
}

fn volume_checkpoint(
    source: &soma::InstanceId,
    destination: &soma::InstanceId,
    checkpoint: &soma::OperationId,
    generation: &soma::GenerationId,
    receipt: &CheckpointVolumeReceipt,
) -> Result<CheckpointVolumeRequest, BackendFailureKind> {
    let rejected = BackendFailureKind::WorkloadRejected;
    let digest = soma::GenerationId::new(&receipt.digest).map_err(|_| rejected)?;
    Ok(CheckpointVolumeRequest {
        source: soma_hostd::InstanceId::from_hex(source.as_str()).map_err(|_| rejected)?,
        destination: soma_hostd::InstanceId::from_hex(destination.as_str())
            .map_err(|_| rejected)?,
        checkpoint: soma_hostd::OperationId::from_hex(checkpoint.as_str()).map_err(|_| rejected)?,
        generation: soma_hostd::GenerationId::new(super::identity::generation_bytes(generation)?)
            .map_err(|_| rejected)?,
        digest: soma_hostd::RequestFingerprint::new(super::identity::generation_bytes(&digest)?)
            .map_err(|_| rejected)?,
    })
}

fn workspace_request(
    checkpoint: CheckpointVolumeRequest,
    operation: &soma::OperationId,
    receipt: &CheckpointVolumeReceipt,
) -> Result<WorkspaceRestoreRequest, BackendFailureKind> {
    let rejected = BackendFailureKind::WorkloadRejected;
    let volume_id = receipt
        .volume_id
        .as_deref()
        .ok_or(BackendFailureKind::Unsupported)?;
    Ok(WorkspaceRestoreRequest {
        checkpoint,
        operation: soma_hostd::OperationId::from_hex(operation.as_str()).map_err(|_| rejected)?,
        volume: VolumeId::from_hex(volume_id).map_err(|_| rejected)?,
    })
}

pub(in crate::backend) fn reconcile(
    instance: &soma::InstanceId,
    operation: &soma::OperationId,
    checkpoint: &soma::OperationId,
    generation: &soma::GenerationId,
) -> Result<(), BackendFailureKind> {
    let unavailable = BackendFailureKind::Unavailable;
    let artifacts = match super::checkpoint::restore_artifacts(instance, generation, checkpoint) {
        Ok(artifacts) => artifacts,
        Err(crate::CheckpointFailure::Unsupported | crate::CheckpointFailure::NotFound) => {
            return Ok(());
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
        PathBuf::from(std::env::var_os(super::runtime::SOCKET_VARIABLE).ok_or(unavailable)?);
    match HostClient::connect(&socket).and_then(|client| client.call(&request)) {
        Ok(Reply::Released { complete: true }) => Ok(()),
        _ => Err(unavailable),
    }
}

#[cfg(test)]
mod tests;
