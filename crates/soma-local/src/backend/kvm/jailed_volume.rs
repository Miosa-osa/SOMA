//! Opens only the volume the host's volume store already certified for this launch.

use std::{
    fs::{File, OpenOptions},
    num::NonZeroU64,
    os::unix::fs::OpenOptionsExt as _,
    path::{Path, PathBuf},
};

use soma::BackendFailureKind;
use soma_hostd::{
    FailureCode, Reply, Request, VolumeId,
    client::HostClient,
    volume::{CheckpointVolumeRequest, VolumeState, WorkspaceRestoreRequest},
};

mod cloned;
mod revert;

pub(super) use cloned::NewClone;

use super::jailed::Launching;
use crate::CheckpointVolumeReceipt;

pub(in crate::backend) use revert::{check, reconcile, recorded, settle};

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
    // The disk made with the machine is no volume of the store.
    let scratch = *volume == super::scratch_volume::current(launch.instance)?;
    let store = std::env::var_os(super::runtime::SOCKET_VARIABLE)
        .filter(|_| !scratch)
        .map(PathBuf::from);
    let instance = soma_hostd::InstanceId::from_hex(launch.instance.as_str())
        .map_err(|_| BackendFailureKind::WorkloadRejected)?;
    let file = open_owned(store.as_deref(), instance, volume, capacity)?;
    Ok((Some(file), Some(capacity)))
}

/// Opens and locks the volume the store at `store` handed out for `instance`, if it is still its.
///
/// The store hands out a path, and gives a volume that no machine holds to the next Instance of
/// its tenant that attaches it, also in the moment before this machine opens it. It moves none
/// whose lock is held, so what it says once the lock is taken stays true. A caller that named a
/// file with no store to ask has the file alone.
pub(super) fn open_owned(
    store: Option<&Path>,
    instance: soma_hostd::InstanceId,
    volume: &soma::VolumeAttachment,
    capacity: NonZeroU64,
) -> Result<File, BackendFailureKind> {
    let file = open_locked(&volume.path, capacity)?;
    let Some(store) = store else {
        return Ok(file);
    };
    let reply = HostClient::connect(store)
        .and_then(|client| client.call(&Request::VolumeOwned { instance }))
        .map_err(|_| BackendFailureKind::Unavailable)?;
    match reply {
        Reply::VolumeOwned { volume: owned, .. } if *owned.as_bytes() == volume.id => Ok(file),
        Reply::VolumeOwned { .. } => Err(BackendFailureKind::ResourceConflict),
        Reply::Failed(code) if code == FailureCode::VolumeMissing as u16 => {
            Err(BackendFailureKind::ResourceConflict)
        }
        refused => Err(refusal(&refused)),
    }
}

fn open_locked(path: &Path, capacity: NonZeroU64) -> Result<File, BackendFailureKind> {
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
    cloned: Option<NewClone>,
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

    /// The copy a fork made, for the machine that runs on it to hold until its launch is answered.
    pub(super) const fn take_clone(&mut self) -> Option<NewClone> {
        self.cloned.take()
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
            cloned: None,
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
    let cloned = match request {
        Request::VolumeCloneCheckpoint(checkpoint) => NewClone::expected(&socket, checkpoint),
        _ => None,
    };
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
                cloned,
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

#[cfg(test)]
mod tests;
