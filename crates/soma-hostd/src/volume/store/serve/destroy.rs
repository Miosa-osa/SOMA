//! Destroying a volume, and finishing a destroy that a crash or a failure cut short.
//!
//! The decision is the synced `DestroyBegin` record.
//! From then on every step tolerates what an earlier attempt already did, so the same call, or
//! the next open of the store, carries the destroy to its end.

use super::super::{
    DirectoryVolumes, VolumeError, VolumeKind, VolumeRecordKind, VolumeSidecar, VolumeState, fs,
    io, now_nanos, reclaim,
};
use crate::{InstanceId, VolumeId};

impl DirectoryVolumes {
    /// Destroys `volume` for `instance`, the Instance a caller named.
    ///
    /// `None` is the store finishing a destroy it already decided, which names nobody.
    pub(super) fn destroy_volume(
        &self,
        volume: VolumeId,
        instance: Option<InstanceId>,
    ) -> Result<(), VolumeError> {
        let mut state = self.turn(&[volume], &[])?;
        let decided = match state.get(&volume) {
            // A workspace destroy names an Instance; data volumes are destroyed via DataVolumeDestroy.
            Some(sidecar) if instance.is_some() && sidecar.kind != VolumeKind::Workspace => {
                return Err(VolumeError::WrongKind(
                    "the volume is a data volume, not a workspace",
                ));
            }
            // A destroy ends the data, so it is refused before anything is recorded unless the
            // caller names the Instance the volume is bound to (SOMA#268).
            Some(sidecar) if instance.is_some_and(|named| sidecar.instance != Some(named)) => {
                return Err(VolumeError::InstanceMismatch(
                    "the volume is bound to another Instance",
                ));
            }
            Some(sidecar) => sidecar.state == VolumeState::Deleting,
            // Off its data mount the root shows no volume, so nothing here says that one is gone.
            None if !self.encrypted => {
                return Err(VolumeError::Encryption(
                    "the volume root is not on this host's encrypted data mount",
                ));
            }
            None if self.destroy_interrupted(volume)? => true,
            // Its data is there and its Instance is not known, so it can be neither erased for
            // this caller nor called gone.
            None if self.occupied(volume) => {
                return Err(VolumeError::Ledger("the volume's sidecar cannot be read"));
            }
            // Destroying a volume that is already gone reaches the same terminal state, so a
            // replay after a lost answer succeeds rather than reporting a volume nobody owns.
            // One that a checkpoint is still being copied to is not gone.
            None => return state.none_is_coming(|coming, _| coming == volume),
        };
        if !decided {
            self.require_unstaged_workspace(volume)?;
        }
        // Do not unlink a disk while a live workspace owns its file description.
        let _guard = self.lock_unused(volume)?;
        if !decided {
            self.transition(VolumeRecordKind::DestroyBegin, volume)?;
            if let Some(sidecar) = state.get_mut(&volume) {
                *sidecar = VolumeSidecar {
                    state: VolumeState::Deleting,
                    last_transition_nanos: now_nanos(),
                    ..sidecar.clone()
                };
            }
        }
        self.finish_destroy(volume)?;
        state.remove(&volume);
        self.forget(volume);
        Ok(())
    }

    /// Whether a destroy of this volume was decided and has not ended.
    ///
    /// # Errors
    ///
    /// Returns [`VolumeError::Ledger`] when a record could not be read, which says neither.
    pub(in crate::volume::store) fn destroy_interrupted(
        &self,
        volume: VolumeId,
    ) -> Result<bool, VolumeError> {
        reclaim::last_record(&self.records.join(volume.hex()))
            .map(|last| last == Some(VolumeRecordKind::DestroyBegin))
            .map_err(|_| VolumeError::Ledger("the volume's records cannot be read"))
    }

    /// Finishes every destroy a stop interrupted, before the store serves anything.
    ///
    /// One that cannot finish now stays deleting, so nothing attaches it and a replayed destroy
    /// tries again.
    /// A root off its data mount shows no volume directory, so there a destroy could only erase
    /// the key and forget a file that is still on the disk; it waits for the mount instead.
    pub(in crate::volume::store) fn resume_destroys(&self) {
        for volume in reclaim::recorded(&self.records) {
            if !matches!(self.destroy_interrupted(volume), Ok(true)) {
                continue;
            }
            if let Ok(mut state) = self.turn(&[volume], &[])
                && let Some(sidecar) = state.get_mut(&volume)
            {
                sidecar.state = VolumeState::Deleting;
            }
            if self.encrypted {
                let _ = self.destroy_volume(volume, None);
            }
        }
    }

    pub(in crate::volume::store) fn finish_destroy(
        &self,
        volume: VolumeId,
    ) -> Result<(), VolumeError> {
        match fs::remove_dir_all(self.directory(volume)) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => {
                return Err(VolumeError::Ledger("volume unlink"));
            }
            _ => {}
        }
        // The unlink is durable before the records that would repeat it are let go.
        #[cfg(unix)]
        fs::File::open(&self.root)
            .and_then(|root| root.sync_all())
            .map_err(|_| VolumeError::Ledger("volume root sync"))?;
        // The file is gone by now. The key goes with it so that none is left without a volume, not
        // to erase anything: no volume data is encrypted with it.
        self.keys
            .destroy(volume)
            .map_err(|_| VolumeError::Encryption("the volume's data key could not be destroyed"))?;
        self.transition(VolumeRecordKind::DestroyEnd, volume)
    }

    /// Locks the volume's file, or answers `None` when it has none left to lock.
    pub(in crate::volume::store) fn lock_unused(
        &self,
        volume: VolumeId,
    ) -> Result<Option<fs::File>, VolumeError> {
        let file = match fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(self.file(volume))
        {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(VolumeError::Ledger("the volume could not be opened")),
        };
        match file.try_lock() {
            Ok(()) => Ok(Some(file)),
            Err(fs::TryLockError::WouldBlock) => {
                Err(VolumeError::Busy("the volume is still in use"))
            }
            Err(fs::TryLockError::Error(_)) => {
                Err(VolumeError::Ledger("the volume lock could not be checked"))
            }
        }
    }
}
