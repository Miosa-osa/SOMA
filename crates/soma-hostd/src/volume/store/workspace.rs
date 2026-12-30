//! Stores the workspace ownership checks around a live handoff.

use std::{
    collections::BTreeMap,
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
};

use super::{
    AttachOutcome, AttachRequest, DetachRequest, DirectoryVolumes, VOLUME_DEVICE, VOLUME_FILE,
    VolumeError, VolumeKind, VolumeRecordKind, VolumeSidecar, VolumeState,
    WORKSPACE_RESTORE_PREFIX, now_nanos, serve::require_unlocked,
};
use crate::{OperationId, VolumeId, volume::VolumeBinding};

const UNREADABLE: VolumeError =
    VolumeError::Ledger("workspace restore staging could not be checked");

/// Whether a restore still holds the replacement it staged, which publishing one moves away.
pub(super) fn holds_stage(restore: &Path) -> Result<bool, VolumeError> {
    match fs::symlink_metadata(restore.join(VOLUME_FILE)) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(_) => Err(UNREADABLE),
    }
}

impl DirectoryVolumes {
    /// Rejects another mutation while a staged replacement can still be opened by its worker.
    /// Callers hold the store's index. A published operation has no staged volume file.
    pub(super) fn require_unstaged_workspace(&self, volume: VolumeId) -> Result<(), VolumeError> {
        for (_, restore) in self.workspace_restores(volume)? {
            if holds_stage(&restore)? {
                return Err(VolumeError::Busy("a workspace restore is staged"));
            }
        }
        Ok(())
    }

    /// The directory of every restore that was staged on this volume and is not in its history.
    pub(super) fn workspace_restores(
        &self,
        volume: VolumeId,
    ) -> Result<Vec<(OperationId, PathBuf)>, VolumeError> {
        let mut restores = Vec::new();
        for entry in fs::read_dir(self.directory(volume)).map_err(|_| UNREADABLE)? {
            let entry = entry.map_err(|_| UNREADABLE)?;
            let name = entry.file_name();
            let Some(operation) = name
                .to_str()
                .and_then(|name| name.strip_prefix(WORKSPACE_RESTORE_PREFIX))
                .and_then(|id| OperationId::from_hex(id).ok())
            else {
                continue;
            };
            if !entry.file_type().map_err(|_| UNREADABLE)?.is_dir() {
                return Err(UNREADABLE);
            }
            restores.push((operation, entry.path()));
        }
        Ok(restores)
    }

    pub(super) fn stage_workspace(
        &self,
        request: &AttachRequest,
    ) -> Result<VolumeBinding, VolumeError> {
        self.check_operation(request.operation, request.fingerprint)?;
        let state = self.turn(&[request.volume], &[request.instance])?;
        let existing = exact_workspace(&state, request)?.clone();
        self.require_encrypted()?;
        self.require_unstaged_workspace(existing.volume)?;
        let path = self.file(existing.volume);
        require_unlocked(&path)?;
        let check = state.check(self, existing.volume, request.instance);
        let repair = check.repair_for(&path, existing.state == VolumeState::Detached)?;
        // The guest writes this file before the attachment is committed. From here on no revision
        // an interrupted restore recorded may still describe the volume, or its reconciliation
        // would take those writes for the restore's own.
        let handed_out = VolumeSidecar {
            last_transition_nanos: now_nanos(),
            ..existing.clone()
        };
        self.write_sidecar(&handed_out)?;
        check.record(handed_out)?;
        Ok(VolumeBinding {
            volume: existing.volume,
            path,
            size_class_gib: existing.size_class_gib,
            repair,
        })
    }

    pub(super) fn publish_workspace(
        &self,
        request: &AttachRequest,
    ) -> Result<AttachOutcome, VolumeError> {
        self.check_operation(request.operation, request.fingerprint)?;
        let mut state = self.turn(&[request.volume], &[])?;
        let existing = exact_workspace(&state, request)?;
        self.require_encrypted()?;
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(self.file(existing.volume))
            .map_err(|_| VolumeError::Ledger("workspace file could not be checked"))?;
        match file.try_lock() {
            Err(fs::TryLockError::WouldBlock) => {}
            _ => return Err(VolumeError::Busy("the worker has no workspace lock")),
        }
        if existing.state != VolumeState::Attached {
            let attached = VolumeSidecar {
                state: VolumeState::Attached,
                last_transition_nanos: now_nanos(),
                ..existing.clone()
            };
            self.transition(VolumeRecordKind::AttachBegin, request.volume)?;
            self.write_sidecar(&attached)?;
            self.transition(VolumeRecordKind::AttachEnd, request.volume)?;
            state.insert(request.volume, attached);
        }
        Ok(AttachOutcome {
            volume: request.volume,
            device: VOLUME_DEVICE,
            state: VolumeState::Attached,
            repair: None,
        })
    }

    pub(super) fn admit_workspace_detach(
        &self,
        request: &DetachRequest,
    ) -> Result<VolumeState, VolumeError> {
        self.check_operation(request.operation, request.fingerprint)?;
        let state = self.turn(&[request.volume], &[])?;
        let existing = state
            .get(&request.volume)
            .ok_or(VolumeError::Missing("the workspace does not exist"))?;
        if existing.kind != VolumeKind::Workspace {
            return Err(VolumeError::WrongKind(
                "the volume is a data volume, not a workspace",
            ));
        }
        if existing.instance != Some(request.instance) || existing.state == VolumeState::Deleting {
            return Err(VolumeError::Busy(
                "the Instance does not own this workspace",
            ));
        }
        Ok(existing.state)
    }

    fn require_encrypted(&self) -> Result<(), VolumeError> {
        if self.encrypted {
            Ok(())
        } else {
            Err(VolumeError::Encryption(
                "workspace root is not on the encrypted mount",
            ))
        }
    }
}

fn exact_workspace<'a>(
    state: &'a BTreeMap<VolumeId, VolumeSidecar>,
    request: &AttachRequest,
) -> Result<&'a VolumeSidecar, VolumeError> {
    let existing = state
        .get(&request.volume)
        .ok_or(VolumeError::Missing("the workspace does not exist"))?;
    DirectoryVolumes::admit(Some(existing), request)?;
    if existing.size_class_gib != request.size_class_gib {
        return Err(VolumeError::Geometry(
            "the requested class is not the workspace's own",
        ));
    }
    if existing.generation != Some(request.generation) || existing.tenant != request.tenant {
        return Err(VolumeError::ChangedIntent);
    }
    Ok(existing)
}
