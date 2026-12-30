//! Client request frames.
//!
//! Two families share one socket. Claim, Release, Inspect, and Reconcile address workers and
//! are the allocator's own contract. Launch, Get, List, and Destroy address Instances and are
//! the lifecycle contract of ADR 0031: they name an Instance, never a worker, so a client can
//! address a Machine it did not create and could not name a host resource if it tried.

mod codec;
mod data_volumes;
mod launch;
mod volumes;

use super::{MAX_FRAME, ProtocolError, array};
use crate::volume::{
    CheckpointVolumeRequest, DataVolumeDestroyRequest, DataVolumeSlotRequest,
    DataVolumeStageRequest, WorkspaceImportRequest, WorkspaceRestoreRequest,
};
use crate::{InstanceId, OperationId, VolumeId, WorkerId};

pub use launch::LaunchFrame;
pub use volumes::{AttachFrame, DetachFrame};

/// One client request.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Request {
    /// Claim one sterile worker and transfer fresh authority for the Instance.
    Claim(LaunchFrame),
    /// Release one assigned or running worker.
    Release {
        /// The worker.
        worker: WorkerId,
    },
    /// Inspect one worker.
    Inspect {
        /// The worker.
        worker: WorkerId,
    },
    /// Reconcile the ledger.
    Reconcile,
    /// Launch one Instance the Host Runtime owns until a terminal operation.
    Launch(LaunchFrame),
    /// Look one live Instance up by its exact identity.
    Get {
        /// The Instance.
        instance: InstanceId,
    },
    /// List one bounded page of live Instances after `after` in identity order.
    List {
        /// The last identity of the previous page, or `None` for the first page.
        after: Option<InstanceId>,
    },
    /// Destroy one Instance; the operation is idempotent.
    Destroy {
        /// The Instance.
        instance: InstanceId,
    },
    /// Attach the durable workspace volume to one Instance, creating it on the first attach.
    VolumeAttach(AttachFrame),
    /// Detach the durable workspace volume from one Instance, keeping its file.
    VolumeDetach(DetachFrame),
    /// Destroy the durable workspace volume, unlinking its file and its data key.
    VolumeDestroy(DetachFrame),
    /// Read one volume's sidecar projection back; it carries no request body.
    VolumeRead {
        /// The volume.
        volume: VolumeId,
    },
    /// Open the volume attached to one Instance for the start that is binding a machine to it.
    ///
    /// The Instance is named rather than the volume, because the caller of a start knows which
    /// Instance it is starting and not which volume the host gave it.
    VolumeOpen {
        /// The Instance.
        instance: InstanceId,
    },
    /// Read which volume one Instance owns, without touching its state.
    ///
    /// A stop needs the identity of the volume it is detaching, and reading it must not attach
    /// one to find out.
    VolumeOwned {
        /// The Instance.
        instance: InstanceId,
    },
    /// Copy a certified checkpoint disk for a distinct Instance.
    VolumeCloneCheckpoint(CheckpointVolumeRequest),
    /// Prepare the already-owned disk for a hot attach without publishing the binding.
    WorkspaceStage(AttachFrame),
    /// Publish an attachment after the authenticated guest mounted the disk.
    WorkspaceCommit(AttachFrame),
    /// Check ownership and operation intent before the guest is asked to unmount.
    WorkspaceAdmitDetach(DetachFrame),
    /// Stage the checkpoint disk under the Instance restore lease.
    WorkspaceRestoreStage(WorkspaceRestoreRequest),
    /// Make the staged disk active after authenticated guest readiness.
    WorkspaceRestorePublish(WorkspaceRestoreRequest),
    /// Discard a staged disk after a failed restore.
    WorkspaceRestoreAbort(WorkspaceRestoreRequest),
    /// Rolls back an exact unfinished broker restore after confirmed worker teardown.
    WorkspaceRestoreReconcile(WorkspaceRestoreRequest),
    /// Import a verified backup into an empty detached workspace.
    WorkspaceImport(WorkspaceImportRequest),
    /// Read whether the volume store would accept a new volume; an older daemon answers `Protocol`.
    VolumeStoreRead,
    /// Reverts the unanswered restore of an Instance whose checkpoint is gone, so that nobody can
    /// state it; an older daemon answers `Protocol`.
    WorkspaceRestoreSettle {
        /// The Instance.
        instance: InstanceId,
        /// The operation of the restore.
        operation: OperationId,
    },
    /// Says the broker's record holds the machine a published restore made, so the disk it
    /// replaced is superseded; an older daemon answers `Protocol` and removes nothing.
    WorkspaceRestoreAnswered {
        /// The Instance.
        instance: InstanceId,
        /// The operation of the restore.
        operation: OperationId,
    },
    /// Stage one portable data volume (creating on first stage) for attach to `(instance, slot)`.
    DataVolumeStage(DataVolumeStageRequest),
    /// Commit a staged portable data volume after the worker holds the lock and the guest mounted it.
    DataVolumeCommit(DataVolumeSlotRequest),
    /// Abort a staged portable data volume without deleting existing data.
    DataVolumeAbort(DataVolumeSlotRequest),
    /// Detach one portable data volume from `(instance, slot)`, keeping its file intact.
    DataVolumeDetach(DataVolumeSlotRequest),
    /// Destroy one detached portable data volume owned by `tenant`.
    DataVolumeDestroy(DataVolumeDestroyRequest),
    /// List every portable data volume attached or staged on `instance`.
    DataVolumeListForInstance {
        /// The Instance.
        instance: InstanceId,
    },
}
