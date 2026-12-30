//! Detach, abort, destroy, and listing for portable extra data volumes (`VolumeKind::Data`).

use crate::{
    InstanceId,
    volume::{
        DataVolumeAttachment, DataVolumeDestroyRequest, DataVolumeSlotRequest, DetachOutcome,
        VolumeError, VolumeKind, VolumeRecordKind, VolumeSidecar, VolumeState,
    },
};

use super::super::{
    DirectoryVolumes, now_nanos,
    serve::{require_data_released, require_unlocked},
};
use super::{attachment_from, require_data_owner, validate_slot, validate_tenant};

impl DirectoryVolumes {
    pub(in crate::volume::store) fn abort_data_volume_impl(
        &self,
        request: &DataVolumeSlotRequest,
    ) -> Result<DetachOutcome, VolumeError> {
        validate_slot(request.slot)?;
        validate_tenant(&request.tenant)?;
        self.check_operation(request.operation, request.fingerprint)?;
        let mut state = self.turn(&[request.volume], &[])?;
        let existing = state
            .get(&request.volume)
            .ok_or(VolumeError::Missing("no sidecar names this data volume"))?
            .clone();
        require_data_owner(&existing, &request.tenant)?;
        match existing.state {
            VolumeState::Deleting => return Err(VolumeError::Busy("a delete is in progress")),
            VolumeState::Detached => {
                return Ok(DetachOutcome {
                    volume: request.volume,
                    state: VolumeState::Detached,
                });
            }
            VolumeState::Attached => {
                return Err(VolumeError::Busy("cannot abort a committed data volume"));
            }
            VolumeState::Staging
                if existing.instance != Some(request.instance)
                    || existing.slot != Some(request.slot) =>
            {
                return Err(VolumeError::InstanceMismatch(
                    "the data volume is staged by another Instance or slot",
                ));
            }
            VolumeState::Staging => {}
        }
        require_unlocked(&self.file(request.volume))?;
        let detached = VolumeSidecar {
            state: VolumeState::Detached,
            instance: None,
            slot: None,
            read_only: false,
            last_transition_nanos: now_nanos(),
            ..existing
        };
        self.write_sidecar(&detached)?;
        state.insert(request.volume, detached);
        Ok(DetachOutcome {
            volume: request.volume,
            state: VolumeState::Detached,
        })
    }

    pub(in crate::volume::store) fn detach_data_volume_impl(
        &self,
        request: &DataVolumeSlotRequest,
    ) -> Result<DetachOutcome, VolumeError> {
        validate_slot(request.slot)?;
        validate_tenant(&request.tenant)?;
        self.check_operation(request.operation, request.fingerprint)?;
        let mut state = self.turn(&[request.volume], &[])?;
        let existing = state
            .get(&request.volume)
            .ok_or(VolumeError::Missing("no sidecar names this data volume"))?
            .clone();
        require_data_owner(&existing, &request.tenant)?;
        match existing.state {
            VolumeState::Deleting => return Err(VolumeError::Busy("a delete is in progress")),
            VolumeState::Detached => {
                return Ok(DetachOutcome {
                    volume: request.volume,
                    state: VolumeState::Detached,
                });
            }
            VolumeState::Attached | VolumeState::Staging
                if existing.instance != Some(request.instance)
                    || existing.slot != Some(request.slot) =>
            {
                return Err(VolumeError::InstanceMismatch(
                    "the data volume is bound to another Instance or slot",
                ));
            }
            VolumeState::Attached | VolumeState::Staging => {}
        }
        let path = self.file(request.volume);
        require_data_released(&path)?;
        let _guard = self.lock_unused(request.volume)?;
        let detached = VolumeSidecar {
            state: VolumeState::Detached,
            instance: None,
            slot: None,
            read_only: false,
            last_transition_nanos: now_nanos(),
            ..existing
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

    pub(in crate::volume::store) fn destroy_data_volume_impl(
        &self,
        request: &DataVolumeDestroyRequest,
    ) -> Result<(), VolumeError> {
        validate_tenant(&request.tenant)?;
        self.check_operation(request.operation, request.fingerprint)?;
        let mut state = self.turn(&[request.volume], &[])?;
        let decided = match state.get(&request.volume) {
            Some(sidecar) => {
                require_data_owner(sidecar, &request.tenant)?;
                match sidecar.state {
                    VolumeState::Attached | VolumeState::Staging => {
                        return Err(VolumeError::AlreadyAttached(
                            "detach the data volume before destroying it",
                        ));
                    }
                    VolumeState::Deleting => true,
                    VolumeState::Detached => false,
                }
            }
            None if !self.encrypted => {
                return Err(VolumeError::Encryption(
                    "the volume root is not on this host's encrypted data mount",
                ));
            }
            None if self.destroy_interrupted(request.volume)? => true,
            None if self.occupied(request.volume) => {
                return Err(VolumeError::Ledger("the volume's sidecar cannot be read"));
            }
            None => return state.none_is_coming(|coming, _| coming == request.volume),
        };
        require_data_released(&self.file(request.volume))?;
        let _guard = self.lock_unused(request.volume)?;
        if !decided {
            self.transition(VolumeRecordKind::DestroyBegin, request.volume)?;
            if let Some(sidecar) = state.get_mut(&request.volume) {
                *sidecar = VolumeSidecar {
                    state: VolumeState::Deleting,
                    last_transition_nanos: now_nanos(),
                    ..sidecar.clone()
                };
            }
        }
        self.finish_destroy(request.volume)?;
        state.remove(&request.volume);
        self.forget(request.volume);
        Ok(())
    }

    pub(in crate::volume::store) fn list_data_volumes_impl(
        &self,
        instance: InstanceId,
    ) -> Result<Vec<DataVolumeAttachment>, VolumeError> {
        let state = self.turn(&[], &[instance])?;
        let mut attached: Vec<DataVolumeAttachment> = state
            .values()
            .filter(|sidecar| {
                sidecar.kind == VolumeKind::Data
                    && sidecar.instance == Some(instance)
                    && matches!(sidecar.state, VolumeState::Attached | VolumeState::Staging)
            })
            .map(attachment_from)
            .collect();
        attached.sort_unstable_by_key(|entry| entry.slot);
        Ok(attached)
    }
}
