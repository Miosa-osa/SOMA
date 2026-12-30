//! Workspace attach transaction, extracted from `serve.rs` to stay inside the source budget.

use super::super::{
    AttachOutcome, AttachRequest, DirectoryVolumes, RepairOutcome, RepairReceipt, VOLUME_DEVICE,
    VolumeError, VolumeKind, VolumeRecordKind, VolumeSidecar, VolumeState, now_nanos,
};
use super::takeover;

impl DirectoryVolumes {
    pub(super) fn attach_workspace(
        &self,
        request: &AttachRequest,
    ) -> Result<AttachOutcome, VolumeError> {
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
        if state.values().any(|sidecar| {
            sidecar.kind == VolumeKind::Workspace
                && sidecar.instance == Some(request.instance)
                && sidecar.volume != request.volume
        }) {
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
        let mut sidecar = VolumeSidecar::workspace(
            request.volume,
            request.instance,
            request.generation,
            request.tenant.clone(),
            existing.map_or(request.size_class_gib, |value| value.size_class_gib),
            VolumeState::Attached,
            existing.map_or([0; 16], |value| value.dek_id),
            existing.map_or_else(now_nanos, |value| value.created_at_nanos),
            now_nanos(),
        );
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
}
