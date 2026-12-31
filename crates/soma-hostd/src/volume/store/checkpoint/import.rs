use super::{DirectoryVolumes, IO_FAILURE, ORIGIN, SIDECAR_FILE, open_archive};
use crate::{
    Request, RequestFingerprint, VolumeError, VolumeId, VolumeKind, VolumeSidecar, VolumeState,
    volume::{CheckpointVolumeBinding, MAX_TENANT_BYTES, WorkspaceImportRequest},
};
use sha2::{Digest as _, Sha256};
use std::{collections::BTreeMap, fs, fs::File};

impl DirectoryVolumes {
    pub(in crate::volume::store) fn install_workspace_backup(
        &self,
        request: &WorkspaceImportRequest,
    ) -> Result<CheckpointVolumeBinding, VolumeError> {
        self.install_verified_workspace(request, || {
            open_archive(request.source, request.checkpoint)
        })
    }

    fn install_verified_workspace(
        &self,
        request: &WorkspaceImportRequest,
        archive: impl FnOnce() -> Result<File, VolumeError>,
    ) -> Result<CheckpointVolumeBinding, VolumeError> {
        if !self.encrypted {
            return Err(VolumeError::Encryption(
                "workspace import requires an encrypted volume store",
            ));
        }
        let target = &request.destination;
        if target.tenant.is_empty()
            || target.tenant.len() > MAX_TENANT_BYTES
            || target.size_class_gib == 0
            || target.operation == request.checkpoint
        {
            return Err(VolumeError::ChangedIntent);
        }
        let intent: [u8; 32] =
            Sha256::digest(Request::WorkspaceImport(request.clone()).encode()).into();
        let operation = RequestFingerprint::new(intent).map_err(|_| IO_FAILURE)?;
        self.check_operation(target.operation, operation)?;
        // Dropped after the index is let go, once the workspace is in it or will not be.
        let _copying = self.copying(target.volume, target.instance)?;
        // Also before the copy, which can take minutes, so that a refusal of the destination does not.
        let state = self.turn(&[target.volume], &[target.instance])?;
        if let Some(existing) = self.replayed_workspace(request, &intent, &state)? {
            return Ok(existing);
        }
        drop(state);
        let pending = self.stage_copy(
            &archive()?,
            target.size_class_gib,
            request.digest.as_bytes(),
        )?;
        pending.write(ORIGIN, &intent)?;

        let mut state = self.turn(&[target.volume], &[target.instance])?;
        if let Some(existing) = self.replayed_workspace(request, &intent, &state)? {
            return Ok(existing);
        }
        self.begin_create(target.volume)?;
        let key = self.keys.seal(target.volume).map_err(|_| IO_FAILURE)?;
        self.keys
            .record(target.volume, &key)
            .map_err(|_| IO_FAILURE)?;
        let now = super::super::now_nanos();
        let sidecar = VolumeSidecar::workspace(
            target.volume,
            target.instance,
            target.generation,
            target.tenant.clone(),
            target.size_class_gib,
            VolumeState::Detached,
            key.dek_id,
            now,
            now,
        );
        pending.write(SIDECAR_FILE, &sidecar.encode().map_err(|_| IO_FAILURE)?)?;
        pending.publish(&self.directory(target.volume))?;
        let binding = self.recovery_binding(&sidecar);
        state.insert(target.volume, sidecar);
        self.finish_copy(target.volume)?;
        Ok(binding)
    }

    /// The workspace this import installed before, or nothing when its destination is free.
    fn replayed_workspace(
        &self,
        request: &WorkspaceImportRequest,
        intent: &[u8; 32],
        state: &BTreeMap<VolumeId, VolumeSidecar>,
    ) -> Result<Option<CheckpointVolumeBinding>, VolumeError> {
        let target = &request.destination;
        if let Some(existing) = state.get(&target.volume) {
            return self.confirm_workspace(request, intent, existing).map(Some);
        }
        if state.values().any(|record| {
            record.kind == VolumeKind::Workspace && record.instance == Some(target.instance)
        }) || self.directory(target.volume).exists()
        {
            return Err(VolumeError::Busy(
                "the destination already owns a workspace",
            ));
        }
        Ok(None)
    }

    fn confirm_workspace(
        &self,
        request: &WorkspaceImportRequest,
        intent: &[u8; 32],
        existing: &VolumeSidecar,
    ) -> Result<CheckpointVolumeBinding, VolumeError> {
        let target = &request.destination;
        if existing.kind != VolumeKind::Workspace
            || existing.state == VolumeState::Deleting
            || existing.instance != Some(target.instance)
            || existing.tenant != target.tenant
            || existing.generation != Some(target.generation)
            || existing.size_class_gib != target.size_class_gib
            || fs::read(self.directory(target.volume).join(ORIGIN))
                .as_deref()
                .ok()
                != Some(intent.as_slice())
        {
            return Err(VolumeError::ChangedIntent);
        }
        self.finish_copy(target.volume)?;
        Ok(self.recovery_binding(existing))
    }
}

#[cfg(test)]
mod tests;
