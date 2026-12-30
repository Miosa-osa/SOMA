//! The volume lifecycle the daemon drives, on the directory-backed store.
//!
//! The store is the truth about which volume exists and who owns it; this is what one attach,
//! detach, destroy, or inspection does to it. The offline filesystem work runs here, in the one
//! order that keeps a volume safe: create, then repair, then bind, each with its write-ahead
//! records around it.

mod attach;
pub(super) mod create;
mod destroy;
mod owner;
mod takeover;

pub(super) use owner::{owned_volume, refusal};
pub(super) use takeover::{require_data_released, require_unlocked};

use super::{
    AttachOutcome, AttachRequest, DetachOutcome, DetachRequest, DirectoryVolumes, VolumeError,
    VolumeKind, VolumeRecordKind, VolumeSidecar, VolumeState, VolumeStore, fs, now_nanos,
};
use crate::volume::service::{
    DataVolumeAttachment, DataVolumeBinding, DataVolumeDestroyRequest, DataVolumeSlotRequest,
    DataVolumeStageRequest, VolumeBinding,
};
use crate::{InstanceId, VolumeId};

impl VolumeStore for DirectoryVolumes {
    fn readiness(&self) -> crate::volume::StoreReadiness {
        self.store_readiness()
    }

    #[cfg(target_os = "linux")]
    fn import_workspace(
        &self,
        request: &crate::volume::WorkspaceImportRequest,
    ) -> Result<crate::volume::CheckpointVolumeBinding, VolumeError> {
        self.install_workspace_backup(request)
    }

    #[cfg(target_os = "linux")]
    fn clone_checkpoint(
        &self,
        request: &crate::volume::CheckpointVolumeRequest,
    ) -> Result<crate::volume::CheckpointVolumeBinding, VolumeError> {
        self.copy_checkpoint(request)
    }

    #[cfg(target_os = "linux")]
    fn recovery_stage(
        &self,
        request: &crate::volume::WorkspaceRestoreRequest,
    ) -> Result<crate::volume::CheckpointVolumeBinding, VolumeError> {
        self.stage_workspace_restore(request)
    }

    #[cfg(target_os = "linux")]
    fn recovery_publish(
        &self,
        request: &crate::volume::WorkspaceRestoreRequest,
    ) -> Result<AttachOutcome, VolumeError> {
        self.activate_workspace_restore(request)
    }

    #[cfg(target_os = "linux")]
    fn recovery_abort(
        &self,
        request: &crate::volume::WorkspaceRestoreRequest,
    ) -> Result<(), VolumeError> {
        self.abort_workspace_restore(request)
    }

    fn stage_live_attach(&self, request: &AttachRequest) -> Result<VolumeBinding, VolumeError> {
        self.stage_workspace(request)
    }

    fn commit_live_attach(&self, request: &AttachRequest) -> Result<AttachOutcome, VolumeError> {
        self.publish_workspace(request)
    }

    fn validate_live_detach(&self, request: &DetachRequest) -> Result<VolumeState, VolumeError> {
        self.admit_workspace_detach(request)
    }

    fn stage_data_volume(
        &self,
        request: &DataVolumeStageRequest,
    ) -> Result<DataVolumeBinding, VolumeError> {
        self.stage_data_volume_impl(request)
    }

    fn commit_data_volume(
        &self,
        request: &DataVolumeSlotRequest,
    ) -> Result<DataVolumeAttachment, VolumeError> {
        self.commit_data_volume_impl(request)
    }

    fn abort_data_volume(
        &self,
        request: &DataVolumeSlotRequest,
    ) -> Result<DetachOutcome, VolumeError> {
        self.abort_data_volume_impl(request)
    }

    fn detach_data_volume(
        &self,
        request: &DataVolumeSlotRequest,
    ) -> Result<DetachOutcome, VolumeError> {
        self.detach_data_volume_impl(request)
    }

    fn destroy_data_volume(&self, request: &DataVolumeDestroyRequest) -> Result<(), VolumeError> {
        self.destroy_data_volume_impl(request)
    }

    fn list_data_volumes_for_instance(
        &self,
        instance: InstanceId,
    ) -> Result<Vec<DataVolumeAttachment>, VolumeError> {
        self.list_data_volumes_impl(instance)
    }

    #[cfg(target_os = "linux")]
    fn recovery_reconcile(
        &self,
        request: &crate::volume::WorkspaceRestoreRequest,
    ) -> Result<(), VolumeError> {
        self.reconcile_workspace_restore(request)
    }

    #[cfg(target_os = "linux")]
    fn recovery_settle(
        &self,
        instance: InstanceId,
        operation: crate::OperationId,
    ) -> Result<(), VolumeError> {
        self.settle_workspace_restore(instance, operation)
    }

    #[cfg(target_os = "linux")]
    fn recovery_answered(
        &self,
        instance: InstanceId,
        operation: crate::OperationId,
    ) -> Result<(), VolumeError> {
        self.note_restore_answered(instance, operation)
    }

    fn attach(&self, request: &AttachRequest) -> Result<AttachOutcome, VolumeError> {
        self.attach_workspace(request)
    }

    fn binding(&self, instance: InstanceId) -> Result<VolumeBinding, VolumeError> {
        // The same rule as an attach: a host whose root is not on its encrypted data mount never
        // hands a tenant's bytes to a machine.
        if !self.encrypted {
            return Err(VolumeError::Encryption(
                "the volume root is not on this host's encrypted data mount",
            ));
        }
        let state = self.turn(&[], &[instance])?;
        let sidecar = owned_volume(state.values(), instance)?.clone();
        self.require_unstaged_workspace(sidecar.volume)?;
        let file = self.file(sidecar.volume);
        takeover::require_unlocked(&file)?;
        let check = state.check(self, sidecar.volume, instance);
        let repair = check.repair_for(&file, sidecar.state == VolumeState::Detached)?;
        let attached = VolumeSidecar {
            state: VolumeState::Attached,
            last_transition_nanos: now_nanos(),
            ..sidecar.clone()
        };
        self.transition(VolumeRecordKind::AttachBegin, sidecar.volume)?;
        self.write_sidecar(&attached)?;
        self.transition(VolumeRecordKind::AttachEnd, sidecar.volume)?;
        check.record(attached)?;
        Ok(VolumeBinding {
            volume: sidecar.volume,
            path: file,
            size_class_gib: sidecar.size_class_gib,
            repair,
        })
    }

    fn owned(&self, instance: InstanceId) -> Result<VolumeSidecar, VolumeError> {
        let state = self.turn(&[], &[instance])?;
        match owned_volume(state.values(), instance) {
            Err(missing @ VolumeError::Missing(_)) => {
                state.none_is_coming(|_, child| child == instance)?;
                Err(missing)
            }
            owned => owned.cloned(),
        }
    }

    fn detach(&self, request: &DetachRequest) -> Result<DetachOutcome, VolumeError> {
        self.check_operation(request.operation, request.fingerprint)?;
        let mut state = self.turn(&[request.volume], &[])?;
        let Some(existing) = state.get(&request.volume) else {
            return Err(VolumeError::Missing("no sidecar names this volume"));
        };
        if existing.kind != VolumeKind::Workspace {
            return Err(VolumeError::WrongKind(
                "the volume is a data volume, not a workspace",
            ));
        }
        if existing.instance != Some(request.instance) {
            return Err(VolumeError::Busy("the volume belongs to another Instance"));
        }
        if existing.state == VolumeState::Deleting {
            return Err(VolumeError::Busy("a delete is in progress"));
        }
        self.require_unstaged_workspace(request.volume)?;
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(self.file(request.volume))
            .map_err(|_| VolumeError::Ledger("the volume file could not be opened for detach"))?;
        match file.try_lock() {
            Ok(()) => {}
            Err(fs::TryLockError::WouldBlock) => {
                return Err(VolumeError::Busy("the volume is still in use"));
            }
            Err(fs::TryLockError::Error(_)) => {
                return Err(VolumeError::Ledger("the volume lock could not be checked"));
            }
        }
        let revision = if existing.state == VolumeState::Detached {
            existing.last_transition_nanos
        } else {
            let revision = now_nanos();
            #[cfg(target_os = "linux")]
            self.note_restore_detached(existing, revision)?;
            revision
        };
        let detached = VolumeSidecar {
            state: VolumeState::Detached,
            last_transition_nanos: revision,
            ..existing.clone()
        };
        self.transition(VolumeRecordKind::DetachBegin, request.volume)?;
        self.write_sidecar(&detached)?;
        self.transition(VolumeRecordKind::DetachEnd, request.volume)?;
        state.insert(request.volume, detached);
        Ok(DetachOutcome {
            volume: request.volume,
            state: VolumeState::Detached,
        })
    }

    fn destroy(&self, volume: VolumeId, instance: InstanceId) -> Result<(), VolumeError> {
        self.destroy_volume(volume, Some(instance))
    }

    fn inspect(&self, volume: VolumeId) -> Result<VolumeSidecar, VolumeError> {
        let state = self.turn(&[volume], &[])?;
        let Some(sidecar) = state.get(&volume) else {
            state.none_is_coming(|coming, _| coming == volume)?;
            return Err(VolumeError::Missing("no sidecar names this volume"));
        };
        Ok(sidecar.clone())
    }
}
