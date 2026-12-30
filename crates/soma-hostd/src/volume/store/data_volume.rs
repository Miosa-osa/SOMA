//! Portable extra data-volume stage and commit lifecycle (`VolumeKind::Data`, slots `0..4`).
//!
//! Unlike slot-6 workspaces, `Data` volumes are bound strictly to their owning `tenant` and carry
//! no `GenerationId` lock, allowing seamless detach and reattach across any Computer, Sandbox, or
//! template on the same host within the same tenant while refusing cross-tenant access.

mod release;

use std::fs;

use crate::volume::{
    DataVolumeAttachment, DataVolumeBinding, DataVolumeSlotRequest, DataVolumeStageRequest,
    EXTRA_VOLUME_SLOTS, MAX_TENANT_BYTES, RepairOutcome, RepairReceipt, VolumeError, VolumeKind,
    VolumeRecordKind, VolumeSidecar, VolumeState, data_volume_device, valid_data_size,
};

use super::{DirectoryVolumes, now_nanos, serve::require_data_released};

impl DirectoryVolumes {
    pub(super) fn stage_data_volume_impl(
        &self,
        request: &DataVolumeStageRequest,
    ) -> Result<DataVolumeBinding, VolumeError> {
        validate_slot(request.slot)?;
        validate_tenant(&request.tenant)?;
        self.check_operation(request.operation, request.fingerprint)?;
        if !self.encrypted {
            return Err(VolumeError::Encryption(
                "the volume root is not on this host's encrypted data mount",
            ));
        }
        let state = self.turn(&[request.volume], &[request.instance])?;
        if state.values().any(|sidecar| {
            sidecar.kind == VolumeKind::Data
                && sidecar.volume != request.volume
                && sidecar.instance == Some(request.instance)
                && sidecar.slot == Some(request.slot)
                && matches!(sidecar.state, VolumeState::Attached | VolumeState::Staging)
        }) {
            return Err(VolumeError::AlreadyAttached(
                "another data volume already occupies this slot",
            ));
        }
        let file = self.file(request.volume);
        if let Some(existing) = state.get(&request.volume).cloned() {
            return self.stage_existing_data_volume(state, existing, request, file);
        }
        self.stage_new_data_volume(state, request, file)
    }

    fn stage_existing_data_volume(
        &self,
        state: super::index::Turn<'_>,
        existing: VolumeSidecar,
        request: &DataVolumeStageRequest,
        file: std::path::PathBuf,
    ) -> Result<DataVolumeBinding, VolumeError> {
        require_data_owner(&existing, &request.tenant)?;
        match existing.state {
            VolumeState::Deleting => return Err(VolumeError::Busy("a delete is in progress")),
            VolumeState::Attached => {
                return Err(VolumeError::AlreadyAttached(
                    "the data volume is already attached",
                ));
            }
            VolumeState::Staging if existing.instance != Some(request.instance) => {
                return Err(VolumeError::AlreadyAttached(
                    "the data volume is being staged by another Instance",
                ));
            }
            VolumeState::Detached | VolumeState::Staging => {}
        }
        if request.size_bytes != 0 && request.size_bytes != existing.size_bytes {
            return Err(VolumeError::Geometry(
                "the requested size does not match the existing data volume",
            ));
        }
        require_data_released(&file)?;
        let clean_detach = existing.state == VolumeState::Detached;
        let check = state.check(self, request.volume, request.instance);
        let repair = check.repair_for(&file, clean_detach)?;
        let staged = VolumeSidecar {
            instance: Some(request.instance),
            slot: Some(request.slot),
            read_only: request.read_only,
            state: VolumeState::Staging,
            last_transition_nanos: now_nanos(),
            ..existing
        };
        self.write_sidecar(&staged)?;
        check.record(staged)?;
        Ok(DataVolumeBinding {
            volume: request.volume,
            slot: request.slot,
            read_only: request.read_only,
            size_bytes: existing.size_bytes,
            path: file,
            repair,
        })
    }

    fn stage_new_data_volume(
        &self,
        state: super::index::Turn<'_>,
        request: &DataVolumeStageRequest,
        file: std::path::PathBuf,
    ) -> Result<DataVolumeBinding, VolumeError> {
        state.none_is_coming(|coming, _| coming == request.volume)?;
        if !valid_data_size(request.size_bytes) {
            return Err(VolumeError::Geometry(
                "data volume size must be 4 KiB-aligned between 4 MiB and 1 TiB",
            ));
        }
        let now = now_nanos();
        let mut sidecar = VolumeSidecar {
            kind: VolumeKind::Data,
            volume: request.volume,
            instance: Some(request.instance),
            generation: None,
            tenant: request.tenant.clone(),
            size_class_gib: u32::try_from(request.size_bytes.div_ceil(1 << 30)).unwrap_or(u32::MAX),
            size_bytes: request.size_bytes,
            slot: Some(request.slot),
            read_only: request.read_only,
            state: VolumeState::Staging,
            dek_id: [0; 16],
            created_at_nanos: now,
            last_transition_nanos: now,
        };
        let check = state.check(self, request.volume, request.instance);
        self.create_volume(request.volume, &mut sidecar, &file)?;
        check.record(VolumeSidecar {
            state: VolumeState::Detached,
            instance: None,
            slot: None,
            read_only: false,
            ..sidecar.clone()
        })?;
        self.write_sidecar(&sidecar)?;
        check.record(sidecar)?;
        Ok(DataVolumeBinding {
            volume: request.volume,
            slot: request.slot,
            read_only: request.read_only,
            size_bytes: request.size_bytes,
            path: file,
            repair: RepairReceipt::new(request.volume, RepairOutcome::Clean, 0, now_nanos()),
        })
    }

    pub(super) fn commit_data_volume_impl(
        &self,
        request: &DataVolumeSlotRequest,
    ) -> Result<DataVolumeAttachment, VolumeError> {
        validate_slot(request.slot)?;
        validate_tenant(&request.tenant)?;
        self.check_operation(request.operation, request.fingerprint)?;
        if !self.encrypted {
            return Err(VolumeError::Encryption(
                "the volume root is not on this host's encrypted data mount",
            ));
        }
        let mut state = self.turn(&[request.volume], &[])?;
        let existing = state
            .get(&request.volume)
            .ok_or(VolumeError::Missing("no sidecar names this data volume"))?
            .clone();
        require_data_owner(&existing, &request.tenant)?;
        match existing.state {
            VolumeState::Deleting => return Err(VolumeError::Busy("a delete is in progress")),
            VolumeState::Attached
                if existing.instance == Some(request.instance)
                    && existing.slot == Some(request.slot) =>
            {
                return Ok(attachment_from(&existing));
            }
            VolumeState::Attached => {
                return Err(VolumeError::AlreadyAttached(
                    "the data volume is already attached elsewhere",
                ));
            }
            VolumeState::Detached => return Err(VolumeError::ChangedIntent),
            VolumeState::Staging
                if existing.instance != Some(request.instance)
                    || existing.slot != Some(request.slot) =>
            {
                return Err(VolumeError::ChangedIntent);
            }
            VolumeState::Staging => {}
        }
        let file = fs::OpenOptions::new()
            .read(true)
            .open(self.file(existing.volume))
            .map_err(|_| VolumeError::Ledger("data volume file could not be checked"))?;
        match file.try_lock() {
            Err(fs::TryLockError::WouldBlock) => {}
            _ => return Err(VolumeError::Busy("the worker has no data volume lock")),
        }
        let attached = VolumeSidecar {
            state: VolumeState::Attached,
            last_transition_nanos: now_nanos(),
            ..existing
        };
        self.transition(VolumeRecordKind::AttachBegin, request.volume)?;
        self.write_sidecar(&attached)?;
        self.transition(VolumeRecordKind::AttachEnd, request.volume)?;
        let out = attachment_from(&attached);
        state.insert(request.volume, attached);
        Ok(out)
    }
}

pub(super) fn validate_slot(slot: u8) -> Result<(), VolumeError> {
    if slot < EXTRA_VOLUME_SLOTS {
        Ok(())
    } else {
        Err(VolumeError::InvalidSlot("extra volume slot must be 0..4"))
    }
}

pub(super) fn validate_tenant(tenant: &str) -> Result<(), VolumeError> {
    if !tenant.is_empty() && tenant.len() <= MAX_TENANT_BYTES {
        Ok(())
    } else {
        Err(VolumeError::WrongTenant(
            "tenant label is empty or too long",
        ))
    }
}

pub(super) fn require_data_owner(sidecar: &VolumeSidecar, tenant: &str) -> Result<(), VolumeError> {
    if sidecar.kind != VolumeKind::Data {
        return Err(VolumeError::WrongKind(
            "the volume is a workspace volume, not a data volume",
        ));
    }
    if sidecar.tenant != tenant {
        return Err(VolumeError::WrongTenant(
            "the data volume belongs to another tenant",
        ));
    }
    Ok(())
}

pub(super) fn attachment_from(sidecar: &VolumeSidecar) -> DataVolumeAttachment {
    let slot = sidecar.slot.unwrap_or(0);
    DataVolumeAttachment {
        volume: sidecar.volume,
        slot,
        read_only: sidecar.read_only,
        size_bytes: sidecar.size_bytes,
        state: sidecar.state,
        device: data_volume_device(slot).unwrap_or("vdd"),
        tenant: sidecar.tenant.clone(),
    }
}
