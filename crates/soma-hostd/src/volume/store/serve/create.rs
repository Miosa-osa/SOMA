//! Create a new volume: seal and record its data key, write its sidecar, then make its file.

use std::path::Path;

use super::super::{
    DirectoryVolumes, VolumeError, VolumeKind, VolumeRecordKind, VolumeSidecar, VolumeState,
    reclaim, scan,
};
use crate::VolumeId;
use crate::volume::repair::CreateError;

/// Bytes in one GiB, the unit a volume's class is stated in.
const GIB: u64 = 1 << 30;

impl DirectoryVolumes {
    /// Creates a volume the store has never held, under its begin and end records.
    ///
    /// One create at a time, from measuring the root's room until the new filesystem has taken its
    /// part of it: creates side by side would all be admitted on the same free bytes. The index
    /// stays free meanwhile, so only another create, or a copy that asks for room, waits.
    pub(in crate::volume::store) fn create_volume(
        &self,
        volume: VolumeId,
        sidecar: &mut VolumeSidecar,
        file: &Path,
    ) -> Result<(), VolumeError> {
        let _creating = self.require_room()?;
        self.begin_create(volume)?;
        let created = self.create_steps(volume, sidecar, file);
        if created.is_err() {
            // What is left when this fails too is removed by the next open.
            scan::undo_create(&self.root, &self.records, self.keys.as_ref(), volume);
        }
        created
    }

    /// Admits and records the start of every create, whichever path the volume comes from.
    ///
    /// An unfinished destroy of the same id is known only by its last record, so a create on top
    /// of it would hide the key that destroy still owes.
    /// Anything already at the volume's path is a volume whose sidecar the store could not read.
    /// A create over it would write the caller's tenant into the sidecar of another tenant's data
    /// and replace its key, so it is refused before anything is written.
    pub(in crate::volume::store) fn begin_create(
        &self,
        volume: VolumeId,
    ) -> Result<(), VolumeError> {
        if self.destroy_interrupted(volume)? {
            return Err(VolumeError::Busy("a delete is in progress"));
        }
        if self.occupied(volume) {
            return Err(VolumeError::Busy("the volume path already holds data"));
        }
        let records = self.records.join(volume.hex());
        reclaim::drop_torn_tail(&records)
            .map_err(|_| VolumeError::Ledger("a torn record could not be removed"))?;
        let fresh = matches!(records.try_exists(), Ok(false));
        let begun = self.transition(VolumeRecordKind::CreateBegin, volume);
        if begun.is_err() && fresh {
            self.forget(volume);
        }
        begun
    }

    fn create_steps(
        &self,
        volume: VolumeId,
        sidecar: &mut VolumeSidecar,
        file: &Path,
    ) -> Result<(), VolumeError> {
        // The data key is sealed and recorded before the sidecar names it, so a volume never
        // exists without the key whose destruction is what proves its destruction.
        // Under the index, because the first seal of a host makes its master key.
        let index = self.lock_index()?;
        let sealed = self
            .keys
            .seal(volume)
            .map_err(|_| VolumeError::Encryption("the volume's data key could not be sealed"))?;
        drop(index);
        self.keys
            .record(volume, &sealed)
            .map_err(|_| VolumeError::Encryption("the volume's data key could not be recorded"))?;
        sidecar.dek_id = sealed.dek_id;
        let detached = match sidecar.kind {
            VolumeKind::Workspace => VolumeSidecar {
                state: VolumeState::Detached,
                ..sidecar.clone()
            },
            VolumeKind::Data => VolumeSidecar {
                state: VolumeState::Detached,
                instance: None,
                slot: None,
                read_only: false,
                ..sidecar.clone()
            },
        };
        self.write_sidecar(&detached)?;
        // The file and its filesystem are created here, so the repair below runs on a real
        // ext4 filesystem rather than on a path that does not exist yet.
        let bytes = match sidecar.kind {
            VolumeKind::Workspace => u64::from(sidecar.size_class_gib) * GIB,
            VolumeKind::Data => sidecar.size_bytes,
        };
        self.make_bytes(volume, file, bytes)?;
        self.transition(VolumeRecordKind::CreateEnd, volume)?;
        Ok(())
    }

    /// Creates the volume's file and filesystem at `bytes`.
    ///
    /// A refusal here is a volume that does not exist: the create is taken back whole, so a later
    /// attach retries rather than inheriting a half-created volume.
    fn make_bytes(&self, volume: VolumeId, file: &Path, bytes: u64) -> Result<(), VolumeError> {
        self.repairs
            .create(volume, file, bytes)
            .map_err(|error| match error {
                CreateError::Occupied => VolumeError::Busy("the volume path already holds data"),
                CreateError::Size(_) => VolumeError::Geometry("the volume class has no size"),
                CreateError::Tool(_) => {
                    VolumeError::FsckFailed("the volume filesystem could not be created")
                }
            })
    }
}
