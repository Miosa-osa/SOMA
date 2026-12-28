//! The volume lifecycle the daemon drives, on the directory-backed store.
//!
//! The store is the truth about which volume exists and who owns it; this is what one attach,
//! detach, destroy, or inspection does to it. The offline filesystem work runs here, in the one
//! order that keeps a volume safe: create, then repair, then bind, each with its write-ahead
//! records around it.

pub(super) mod create;
mod destroy;
mod owner;
mod takeover;

pub(super) use owner::{owned_volume, refusal};
pub(super) use takeover::require_unlocked;

use super::{
    AttachOutcome, AttachRequest, DetachOutcome, DetachRequest, DirectoryVolumes, RepairOutcome,
    RepairReceipt, VOLUME_DEVICE, VolumeError, VolumeRecordKind, VolumeSidecar, VolumeState,
    VolumeStore, fs, now_nanos,
};
use crate::volume::service::VolumeBinding;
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
        self.check_operation(request.operation, request.fingerprint)?;
        // A host whose volume root is not on its encrypted data mount refuses the attach before
        // anything is created, so a tenant's bytes are never written to unencrypted disk.
        if !self.encrypted {
            return Err(VolumeError::Encryption(
                "the volume root is not on this host's encrypted data mount",
            ));
        }
        let state = self.turn(&[request.volume], &[request.instance])?;
        let current = takeover::current(
            state.get(&request.volume),
            request,
            &self.file(request.volume),
        )?;
        Self::admit(current.as_ref(), request)?;
        if state
            .values()
            .any(|sidecar| sidecar.instance == request.instance && sidecar.volume != request.volume)
        {
            return Err(VolumeError::Busy(
                "the Instance already owns another volume",
            ));
        }
        let existing = state.get(&request.volume);
        if existing.is_some() {
            self.require_unstaged_workspace(request.volume)?;
            // Also for the Instance that owns it: a repair cannot run on a file its machine holds,
            // and would report a sound volume as one whose check failed.
            takeover::require_unlocked(&self.file(request.volume))?;
        }
        let mut sidecar = VolumeSidecar {
            volume: request.volume,
            instance: request.instance,
            generation: request.generation,
            tenant: request.tenant.clone(),
            size_class_gib: existing.map_or(request.size_class_gib, |value| value.size_class_gib),
            state: VolumeState::Attached,
            dek_id: existing.map_or([0; 16], |value| value.dek_id),
            created_at_nanos: existing.map_or_else(now_nanos, |value| value.created_at_nanos),
            last_transition_nanos: now_nanos(),
        };
        let file = self.file(request.volume);
        let prior_state = existing.map(|value| value.state);
        let check = state.check(self, request.volume, request.instance);
        let receipt = if let Some(prior) = prior_state {
            check.repair_for(&file, prior == VolumeState::Detached)?
        } else {
            self.create_volume(request.volume, &mut sidecar, &file)?;
            // It exists from here on, whatever the rest of this attach answers. One the index did
            // not hold could be neither attached again nor destroyed before a restart.
            check.record(VolumeSidecar {
                state: VolumeState::Detached,
                ..sidecar.clone()
            })?;
            // Freshly formatted under the volume lock and never mounted; skip redundant e2fsck.
            RepairReceipt::new(request.volume, RepairOutcome::Clean, 0, now_nanos())
        };
        self.transition(VolumeRecordKind::AttachBegin, request.volume)?;
        self.write_sidecar(&sidecar)?;
        self.transition(VolumeRecordKind::AttachEnd, request.volume)?;
        check.record(sidecar)?;
        Ok(AttachOutcome {
            volume: request.volume,
            device: VOLUME_DEVICE,
            state: VolumeState::Attached,
            repair: Some(receipt),
        })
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
        // A start resolves the volume this Instance owns, detached or already attached: a stop
        // leaves it detached, and a start is what reattaches it. A volume a delete is in progress
        // on is not one a machine may be given.
        let sidecar = owned_volume(state.values(), instance)?.clone();
        self.require_unstaged_workspace(sidecar.volume)?;
        let file = self.file(sidecar.volume);
        takeover::require_unlocked(&file)?;
        // The repair runs here rather than in the guest, on a file no machine holds yet: this is
        // the one place a start can check the filesystem without racing a running guest.
        let check = state.check(self, sidecar.volume, instance);
        let repair = check.repair_for(&file, sidecar.state == VolumeState::Detached)?;
        // The start reattaches: the sidecar says attached before the machine exists, so a start
        // interrupted between here and a running guest leaves a volume the next start finds and
        // attaches again, rather than one no Instance owns.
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
        if existing.instance != request.instance {
            return Err(VolumeError::Busy("the volume belongs to another Instance"));
        }
        if existing.state == VolumeState::Deleting {
            return Err(VolumeError::Busy("a delete is in progress"));
        }
        self.require_unstaged_workspace(request.volume)?;
        // This inode is held for the lifetime of a worker. Keep the lock until
        // the detached sidecar and its ledger have both been published.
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
        // A volume that is already detached keeps its revision: nothing was written to it since,
        // and an interrupted restore is reverted only over a revision it knows.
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
