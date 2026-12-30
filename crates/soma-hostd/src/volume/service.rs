//! The volume operations the Host Runtime performs, behind one seam.
//!
//! The daemon drives these through [`VolumeStore`], which is the same shape as the
//! `WorkerLauncher` and `ResourceBroker` seams: the Host owns the behavior, the seam makes every
//! policy testable without a kernel, and a second adapter can carry the same semantics without
//! speaking this socket.

mod data;
mod recovery;
mod types;

use crate::{InstanceId, OperationId, VolumeId};

use super::error::VolumeError;
use super::readiness::StoreReadiness;
use super::sidecar::{VolumeSidecar, VolumeState};

pub use data::{
    DataVolumeAttachment, DataVolumeBinding, DataVolumeDestroyRequest, DataVolumeSlotRequest,
    DataVolumeStageRequest,
};
pub use recovery::{
    CheckpointVolumeBinding, CheckpointVolumeRequest, WorkspaceImportRequest,
    WorkspaceRestoreRequest,
};
pub use types::{
    AttachOutcome, AttachRequest, DetachOutcome, DetachRequest, VOLUME_DEVICE, VolumeBinding,
};

/// The volume lifecycle seam the daemon drives.
pub trait VolumeStore {
    /// Reads whether this store would accept a new volume, changing nothing.
    fn readiness(&self) -> StoreReadiness {
        StoreReadiness::UNSERVED
    }

    /// Validates and repairs the workspace this running Instance already owns.
    ///
    /// # Errors
    ///
    /// Refuses a missing workspace, wrong owner or unsuccessful offline repair.
    fn stage_live_attach(&self, _request: &AttachRequest) -> Result<VolumeBinding, VolumeError> {
        Err(VolumeError::Missing(
            "live workspace attachment is unavailable",
        ))
    }

    /// Records a successful mount after the worker holds the locked backing.
    ///
    /// # Errors
    ///
    /// Refuses an unlocked file or a workspace whose owner or intent differs.
    fn commit_live_attach(&self, _request: &AttachRequest) -> Result<AttachOutcome, VolumeError> {
        Err(VolumeError::Missing(
            "live workspace attachment is unavailable",
        ))
    }

    /// Checks the requested ownership and operation identity before guest unmount.
    ///
    /// # Errors
    ///
    /// Refuses an unknown workspace, a conflicting owner, or a changed operation.
    fn validate_live_detach(&self, _request: &DetachRequest) -> Result<VolumeState, VolumeError> {
        Err(VolumeError::Missing("live workspace detach is unavailable"))
    }

    /// Stages (creating if absent) one portable extra data volume for `(instance, slot)`.
    ///
    /// # Errors
    ///
    /// Refuses wrong tenant, wrong kind, invalid slot/size, occupied slot, or held lock.
    fn stage_data_volume(
        &self,
        _request: &DataVolumeStageRequest,
    ) -> Result<DataVolumeBinding, VolumeError> {
        Err(VolumeError::Missing("data volumes are unavailable"))
    }

    /// Commits a staged extra data volume after the worker holds its exclusive lock.
    ///
    /// # Errors
    ///
    /// Refuses an unlocked file, wrong tenant, or mismatched staging state.
    fn commit_data_volume(
        &self,
        _request: &DataVolumeSlotRequest,
    ) -> Result<DataVolumeAttachment, VolumeError> {
        Err(VolumeError::Missing("data volumes are unavailable"))
    }

    /// Rolls back a staged extra data volume to `Detached` without deleting customer data.
    ///
    /// # Errors
    ///
    /// Refuses an attached volume, wrong tenant, or a file still locked by a worker.
    fn abort_data_volume(
        &self,
        _request: &DataVolumeSlotRequest,
    ) -> Result<DetachOutcome, VolumeError> {
        Err(VolumeError::Missing("data volumes are unavailable"))
    }

    /// Detaches one portable extra data volume after the worker released its descriptor.
    ///
    /// # Errors
    ///
    /// Refuses wrong tenant, wrong Instance/slot, or a file still locked by a worker.
    fn detach_data_volume(
        &self,
        _request: &DataVolumeSlotRequest,
    ) -> Result<DetachOutcome, VolumeError> {
        Err(VolumeError::Missing("data volumes are unavailable"))
    }

    /// Destroys one detached portable extra data volume owned by `tenant`.
    ///
    /// # Errors
    ///
    /// Refuses wrong tenant, wrong kind, an attached volume, or a file still in use.
    fn destroy_data_volume(&self, _request: &DataVolumeDestroyRequest) -> Result<(), VolumeError> {
        Err(VolumeError::Missing("data volumes are unavailable"))
    }

    /// Lists all portable extra data volumes currently attached or staged for `instance`.
    ///
    /// # Errors
    ///
    /// Returns [`VolumeError`] if the volume store index cannot be read.
    fn list_data_volumes_for_instance(
        &self,
        _instance: InstanceId,
    ) -> Result<Vec<DataVolumeAttachment>, VolumeError> {
        Ok(Vec::new())
    }

    /// Imports a saved disk into a fresh, detached destination workspace.
    ///
    /// # Errors
    ///
    /// Refuses an existing workspace with different intent, unverified blocks, or unsafe storage.
    fn import_workspace(
        &self,
        _request: &WorkspaceImportRequest,
    ) -> Result<CheckpointVolumeBinding, VolumeError> {
        Err(VolumeError::Missing("workspace import is unavailable"))
    }

    /// Copies and binds a saved disk without modifying the disk it was captured from.
    ///
    /// # Errors
    ///
    /// Refuses an unsafe or unavailable encrypted store, changed intent, or a bad saved disk.
    fn clone_checkpoint(
        &self,
        _request: &CheckpointVolumeRequest,
    ) -> Result<CheckpointVolumeBinding, VolumeError> {
        Err(VolumeError::Missing(
            "checkpoint volume cloning is unavailable",
        ))
    }

    /// Prepares a replacement for the workspace named by an existing restore lease.
    ///
    /// # Errors
    ///
    /// Refuses mismatched ownership or an invalid checkpoint.
    fn recovery_stage(
        &self,
        _request: &WorkspaceRestoreRequest,
    ) -> Result<CheckpointVolumeBinding, VolumeError> {
        Err(VolumeError::Missing("workspace recovery is unavailable"))
    }

    /// Publishes the replacement after the recovered worker has mounted it.
    ///
    /// # Errors
    ///
    /// Refuses an unconfirmed worker or a changed restore intent.
    fn recovery_publish(
        &self,
        _request: &WorkspaceRestoreRequest,
    ) -> Result<AttachOutcome, VolumeError> {
        Err(VolumeError::Missing("workspace recovery is unavailable"))
    }

    /// Discards an unpublished workspace after the failed worker released it.
    ///
    /// # Errors
    ///
    /// Refuses a worker still using the replacement or a changed intent.
    fn recovery_abort(&self, _request: &WorkspaceRestoreRequest) -> Result<(), VolumeError> {
        Err(VolumeError::Missing("workspace recovery is unavailable"))
    }

    /// Reconciles the workspace of an exact unfinished broker restore after worker teardown.
    ///
    /// # Errors
    ///
    /// Refuses a changed intent, unexpected volume revision, or a live worker.
    fn recovery_reconcile(&self, _request: &WorkspaceRestoreRequest) -> Result<(), VolumeError> {
        Err(VolumeError::Missing("workspace recovery is unavailable"))
    }

    /// Reverts whatever an unanswered restore of this Instance left, named by its operation alone.
    ///
    /// # Errors
    ///
    /// Refuses an unexpected volume revision or a live worker.
    fn recovery_settle(
        &self,
        _instance: InstanceId,
        _operation: OperationId,
    ) -> Result<(), VolumeError> {
        Err(VolumeError::Missing("workspace recovery is unavailable"))
    }

    /// Notes that the restore under `operation` was answered: its previous disk is superseded.
    ///
    /// # Errors
    ///
    /// Refuses a restore that was never published, or whose volume has left this Instance.
    fn recovery_answered(
        &self,
        _instance: InstanceId,
        _operation: OperationId,
    ) -> Result<(), VolumeError> {
        Err(VolumeError::Missing("workspace recovery is unavailable"))
    }

    /// Creates the volume on first attach, repairs it offline, and binds it to the Instance.
    ///
    /// # Errors
    ///
    /// Returns [`VolumeError`] on refusal.
    fn attach(&self, request: &AttachRequest) -> Result<AttachOutcome, VolumeError>;

    /// Flushes and detaches the volume from its Instance, leaving the file in place.
    ///
    /// # Errors
    ///
    /// Returns [`VolumeError`] on refusal.
    fn detach(&self, request: &DetachRequest) -> Result<DetachOutcome, VolumeError>;

    /// Opens the volume attached to one Instance, repairing it for the start that asked.
    ///
    /// # Errors
    ///
    /// Returns [`VolumeError`] on refusal.
    fn binding(&self, instance: InstanceId) -> Result<VolumeBinding, VolumeError>;

    /// Reads the volume one Instance owns, without touching its state.
    ///
    /// # Errors
    ///
    /// Returns [`VolumeError::Missing`] when no volume belongs to this Instance.
    fn owned(&self, instance: InstanceId) -> Result<VolumeSidecar, VolumeError>;

    /// Destroys the volume file and its data key, for the Instance the volume is bound to.
    ///
    /// # Errors
    ///
    /// Returns [`VolumeError`] on refusal.
    fn destroy(&self, volume: VolumeId, instance: InstanceId) -> Result<(), VolumeError>;

    /// Returns the sidecar projection of one volume.
    ///
    /// # Errors
    ///
    /// Returns [`VolumeError::Missing`] when no sidecar names this volume.
    fn inspect(&self, volume: VolumeId) -> Result<VolumeSidecar, VolumeError>;
}
