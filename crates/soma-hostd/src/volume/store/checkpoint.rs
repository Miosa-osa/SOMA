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
use super::{DirectoryVolumes, SIDECAR_FILE, reclaim, scan::ORIGIN};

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
    Request, VolumeId, VolumeKind, VolumeRecordKind, VolumeSidecar, VolumeState,
    volume::{CheckpointVolumeBinding, CheckpointVolumeRequest, placement},
};
#[cfg(test)]
use sparse_copy::clone_sparse;
#[cfg(target_os = "linux")]
use sparse_copy::copied_bytes;
use stage::Staging;
#[cfg(target_os = "linux")]
pub(super) use stage::remove_interrupted_stage;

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
        let id = VolumeId::of_fork(request.destination).map_err(|_| IO_FAILURE)?;
        let path = self.directory(id);
        let intent: [u8; 32] =
            Sha256::digest(Request::VolumeCloneCheckpoint(*request).encode()).into();
        // Dropped after the index is let go, once the copy is in it or will not be.
        let _copying = self.copying(id, request.destination)?;
        let state = self.turn(&[id], &[request.source, request.destination])?;
        if let Some(existing) = state.get(&id) {
            if existing.kind != VolumeKind::Workspace
                || existing.instance != Some(request.destination)
                || existing.state != VolumeState::Attached
                || fs::read(path.join(ORIGIN)).as_deref().ok() != Some(intent.as_slice())
            {
                return Err(VolumeError::ChangedIntent);
            }
            self.finish_copy(id)?;
            return Ok(self.recovery_binding(existing));
        }
        if state.values().any(|record| {
            record.kind == VolumeKind::Workspace && record.instance == Some(request.destination)
        }) || path.exists()
        {
            return Err(VolumeError::Busy(
                "the recovery Instance already owns a workspace",
            ));
        }
        let source = super::serve::owned_volume(state.values(), request.source)?;
        if source.generation != Some(request.generation) {
            return Err(VolumeError::ChangedIntent);
        }
        let source = source.clone();
        // Copying a large disk can take minutes. Do not hold the store lock while reading it.
        drop(state);
        let (archive, archive_attest) =
            open_archive_with_attestation(request.source, request.checkpoint)?;
        let pending = self.stage_copy_attested(
            &archive,
            archive_attest,
            source.size_class_gib,
            request.digest.as_bytes(),
        )?;
        pending.write(ORIGIN, &intent)?;

        let mut state = self.turn(&[id], &[request.source, request.destination])?;
        let now_owned = super::serve::owned_volume(state.values(), request.source)?;
        if !same_disk(&source, now_owned) {
            return Err(VolumeError::ChangedIntent);
        }
        if state.contains_key(&id)
            || state.values().any(|record| {
                record.kind == VolumeKind::Workspace && record.instance == Some(request.destination)
            })
            || path.exists()
        {
            return Err(VolumeError::Busy(
                "the recovery Instance already owns a workspace",
            ));
        }
        self.begin_create(id)?;
        let key = self.keys.seal(id).map_err(|_| IO_FAILURE)?;
        self.keys.record(id, &key).map_err(|_| IO_FAILURE)?;
        let now = super::now_nanos();
        let restored = VolumeSidecar {
            volume: id,
            instance: Some(request.destination),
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

    /// Copies a saved disk beside the volumes, once the root has room for all of it.
    ///
    /// The turn at the room is not held during the copy, which can take minutes.
    fn stage_copy(
        &self,
        archive: &File,
        size_class_gib: u32,
        digest: &[u8; 32],
    ) -> Result<Staging, VolumeError> {
        self.stage_copy_attested(archive, None, size_class_gib, digest)
    }

    /// Materializes a saved disk beside the volumes once the root has room, using `FICLONE` when
    /// a local `volume.attest` vouches for `archive` and falling back to sparse verification.
    fn stage_copy_attested(
        &self,
        archive: &File,
        archive_attest: Option<VolumeAttestation>,
        size_class_gib: u32,
        digest: &[u8; 32],
    ) -> Result<Staging, VolumeError> {
        let length = u64::from(size_class_gib) << 30;
        // Dropped after a failed copy has been removed, and once a finished one is on the disk.
        let _promised = self.promise_room(copied_bytes(archive, length)?)?;
        let pending = Staging::new(&self.root)?;
        stage_checkpoint_volume(archive, &pending, length, digest, archive_attest)?;
        Ok(pending)
    }

    fn finish_copy(&self, volume: VolumeId) -> Result<(), VolumeError> {
        File::open(&self.root)
            .and_then(|directory| directory.sync_all())
            .map_err(|_| IO_FAILURE)?;
        // An end that one failed write tore states nothing, so it is written again.
        match reclaim::last_record(&self.records.join(volume.hex())) {
            Ok(Some(VolumeRecordKind::CreateBegin)) => {
                self.transition(VolumeRecordKind::CreateEnd, volume)
            }
            Ok(Some(_)) => Ok(()),
            Ok(None) | Err(_) => Err(IO_FAILURE),
        }
    }

    fn recovery_binding(&self, restored: &VolumeSidecar) -> CheckpointVolumeBinding {
        CheckpointVolumeBinding {
            volume: restored.volume,
            path: self.file(restored.volume),
            size_class_gib: restored.size_class_gib,
        }
    }
}

/// Whether both sidecars describe one disk of one Generation.
///
/// The source may stop or start during the copy: its saved disk does not change with that.
#[cfg(target_os = "linux")]
fn same_disk(before: &VolumeSidecar, now: &VolumeSidecar) -> bool {
    let unattached = |sidecar: &VolumeSidecar| VolumeSidecar {
        state: VolumeState::Detached,
        last_transition_nanos: 0,
        ..sidecar.clone()
    };
    unattached(before) == unattached(now)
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

#[cfg(all(test, target_os = "linux"))]
mod source_tests;
#[cfg(test)]
mod tests;
