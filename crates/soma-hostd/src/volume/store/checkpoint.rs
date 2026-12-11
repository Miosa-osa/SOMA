//! Install a checkpoint's disk in an independent durable workspace.

#[cfg(target_os = "linux")]
use std::{
    fs::{self, File, OpenOptions},
    os::unix::fs::{MetadataExt as _, OpenOptionsExt as _},
    path::{Path, PathBuf},
};

#[cfg(target_os = "linux")]
use sha2::{Digest as _, Sha256};

use super::VOLUME_FILE;
#[cfg(target_os = "linux")]
use super::{DirectoryVolumes, SIDECAR_FILE};

#[cfg(target_os = "linux")]
mod attest;
#[cfg(target_os = "linux")]
mod import;
#[cfg(target_os = "linux")]
mod replace;
mod sparse_copy;
mod stage;

#[cfg(target_os = "linux")]
use attest::{VolumeAttestation, read_archive_attestation, stage_checkpoint_volume};

use crate::VolumeError;
#[cfg(target_os = "linux")]
use crate::{
    Request, VolumeId, VolumeRecord, VolumeRecordKind, VolumeSidecar, VolumeState,
    volume::{CheckpointVolumeBinding, CheckpointVolumeRequest, placement},
};
use sparse_copy::clone_sparse;
use stage::Staging;
#[cfg(target_os = "linux")]
pub(super) use stage::remove_interrupted_stage;

#[cfg(target_os = "linux")]
const ORIGIN: &str = "checkpoint-origin";
const IO_FAILURE: VolumeError = VolumeError::Ledger("checkpoint volume storage");
const BAD_SNAPSHOT: VolumeError =
    VolumeError::Geometry("the saved volume differs from its checkpoint");

#[cfg(target_os = "linux")]
impl DirectoryVolumes {
    pub(super) fn copy_checkpoint(
        &self,
        request: &CheckpointVolumeRequest,
    ) -> Result<CheckpointVolumeBinding, VolumeError> {
        if !self.encrypted || request.source == request.destination {
            return Err(VolumeError::Encryption(
                "recovery requires an independent encrypted workspace",
            ));
        }
        let id = recovery_id(request)?;
        let path = self.directory(id);
        let intent: [u8; 32] =
            Sha256::digest(Request::VolumeCloneCheckpoint(*request).encode()).into();
        let state = self.state.lock().map_err(|_| IO_FAILURE)?;
        if let Some(existing) = state.get(&id) {
            if existing.instance != request.destination
                || existing.state != VolumeState::Attached
                || fs::read(path.join(ORIGIN)).as_deref().ok() != Some(intent.as_slice())
            {
                return Err(VolumeError::ChangedIntent);
            }
            self.finish_copy(id)?;
            return Ok(self.recovery_binding(existing));
        }
        if state
            .values()
            .any(|record| record.instance == request.destination)
            || path.exists()
        {
            return Err(VolumeError::Busy(
                "the recovery Instance already owns a workspace",
            ));
        }
        let source = super::serve::owned_volume(state.values(), request.source)?;
        if source.generation != request.generation {
            return Err(VolumeError::ChangedIntent);
        }
        let source = source.clone();
        // Copying a large disk can take minutes. Do not hold the store lock while reading it.
        drop(state);
        let (archive, archive_attest) =
            open_archive_with_attestation(request.source, request.checkpoint)?;
        let pending = Staging::new(&self.root)?;
        stage_checkpoint_volume(
            &archive,
            &pending,
            u64::from(source.size_class_gib) << 30,
            request.digest.as_bytes(),
            archive_attest,
        )?;
        pending.write(ORIGIN, &intent)?;

        let mut state = self.state.lock().map_err(|_| IO_FAILURE)?;
        if super::serve::owned_volume(state.values(), request.source)? != &source {
            return Err(VolumeError::ChangedIntent);
        }
        if state.contains_key(&id)
            || state
                .values()
                .any(|record| record.instance == request.destination)
            || path.exists()
        {
            return Err(VolumeError::Busy(
                "the recovery Instance already owns a workspace",
            ));
        }
        self.transition(VolumeRecordKind::CreateBegin, id)?;
        let key = self.keys.seal(id).map_err(|_| IO_FAILURE)?;
        self.keys.record(id, &key).map_err(|_| IO_FAILURE)?;
        let now = super::now_nanos();
        let restored = VolumeSidecar {
            volume: id,
            instance: request.destination,
            state: VolumeState::Attached,
            dek_id: key.dek_id,
            created_at_nanos: now,
            last_transition_nanos: now,
            ..source
        };
        pending.write(SIDECAR_FILE, &restored.encode().map_err(|_| IO_FAILURE)?)?;
        pending.publish(&path)?;
        let binding = self.recovery_binding(&restored);
        state.insert(id, restored);
        self.finish_copy(id)?;
        Ok(binding)
    }

    fn finish_copy(&self, volume: VolumeId) -> Result<(), VolumeError> {
        File::open(&self.root)
            .and_then(|directory| directory.sync_all())
            .map_err(|_| IO_FAILURE)?;
        let latest = fs::read_dir(self.records.join(volume.hex()))
            .map_err(|_| IO_FAILURE)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| IO_FAILURE)?
            .into_iter()
            .max_by_key(fs::DirEntry::file_name)
            .ok_or(IO_FAILURE)?;
        let bytes = fs::read(latest.path()).map_err(|_| IO_FAILURE)?;
        let record = VolumeRecord::decode(&bytes).ok_or(IO_FAILURE)?;
        if record.volume != volume {
            return Err(IO_FAILURE);
        }
        if record.kind == VolumeRecordKind::CreateBegin {
            self.transition(VolumeRecordKind::CreateEnd, volume)?;
        }
        Ok(())
    }

    fn recovery_binding(&self, restored: &VolumeSidecar) -> CheckpointVolumeBinding {
        CheckpointVolumeBinding {
            volume: restored.volume,
            path: self.file(restored.volume),
            size_class_gib: restored.size_class_gib,
        }
    }
}

#[cfg(target_os = "linux")]
fn recovery_id(request: &CheckpointVolumeRequest) -> Result<VolumeId, VolumeError> {
    let mut hash = Sha256::new();
    hash.update(b"soma.workspace.checkpoint.clone.v1");
    hash.update(request.destination.as_bytes());
    let digest = hash.finalize();
    let mut id = [0; 16];
    id.copy_from_slice(&digest[..16]);
    VolumeId::new(id).map_err(|_| IO_FAILURE)
}

#[cfg(target_os = "linux")]
fn open_archive(
    source: crate::InstanceId,
    checkpoint: crate::OperationId,
) -> Result<File, VolumeError> {
    open_archive_with_attestation(source, checkpoint).map(|(file, _)| file)
}

#[cfg(target_os = "linux")]
fn open_archive_with_attestation(
    source: crate::InstanceId,
    checkpoint: crate::OperationId,
) -> Result<(File, Option<VolumeAttestation>), VolumeError> {
    let root = PathBuf::from(
        std::env::var_os("SOMA_CHECKPOINT_DIR")
            .ok_or(VolumeError::Missing("checkpoint storage is unavailable"))?,
    );
    let archive = root.join(format!("{}.{}", source.hex(), checkpoint.hex()));
    let configured = std::env::var(placement::ENCRYPTED_MOUNT_ENV).ok();
    let mount = placement::encrypted_mount_name(configured.as_deref());
    let private = |path: &Path| {
        fs::symlink_metadata(path)
            .is_ok_and(|meta| meta.is_dir() && meta.mode().trailing_zeros() >= 6)
    };
    if !root.is_absolute()
        || !private(&root)
        || !private(&archive)
        || !placement::root_is_encrypted(&archive, &mount).map_err(|_| IO_FAILURE)?
    {
        return Err(VolumeError::Encryption(
            "checkpoint storage is unavailable or unencrypted",
        ));
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(archive.join("volume.raw"))
        .map_err(|_| VolumeError::Missing("the checkpoint disk is unavailable"))?;
    let attestation = read_archive_attestation(&archive);
    Ok((file, attestation))
}

#[cfg(test)]
mod tests;
