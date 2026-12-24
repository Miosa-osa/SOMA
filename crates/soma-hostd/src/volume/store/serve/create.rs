//! Create a new volume: seal and record its data key, write its sidecar, then make its file.

use std::{path::Path, sync::PoisonError};

use super::super::{
    DirectoryVolumes, VolumeError, VolumeRecordKind, VolumeSidecar, VolumeState, scan,
};
use crate::VolumeId;
use crate::volume::repair::CreateError;

/// Bytes in one GiB, the unit a volume's class is stated in.
const GIB: u64 = 1 << 30;

/// Free bytes the volume root keeps for the volumes it already holds.
pub(in crate::volume::store) const VOLUME_ROOT_RESERVE: u64 = GIB;

impl DirectoryVolumes {
    /// Creates a volume the store has never held, under its begin and end records.
    ///
    /// One create at a time, from measuring the root's room until the new filesystem has taken its
    /// part of it: creates side by side would all be admitted on the same free bytes. The index
    /// stays free meanwhile, so only another create waits.
    pub(super) fn create_volume(
        &self,
        volume: VolumeId,
        sidecar: &mut VolumeSidecar,
        file: &Path,
    ) -> Result<(), VolumeError> {
        // It guards no data, so a create that panicked under it leaves nothing to refuse.
        let _creating = self.creating.lock().unwrap_or_else(PoisonError::into_inner);
        self.require_room()?;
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
        if self.destroy_interrupted(volume) {
            return Err(VolumeError::Busy("a delete is in progress"));
        }
        if self.occupied(volume) {
            return Err(VolumeError::Busy("the volume path already holds data"));
        }
        let fresh = matches!(self.records.join(volume.hex()).try_exists(), Ok(false));
        let begun = self.transition(VolumeRecordKind::CreateBegin, volume);
        if begun.is_err() && fresh {
            self.forget(volume);
        }
        begun
    }

    /// Refuses a new volume when the volume root has less free space than its reserve.
    ///
    /// Volumes are sparse, so a new one takes little at first, but its filesystem is written at
    /// once and every volume the root already holds grows into the same free space. A root
    /// below its reserve answers a capacity refusal the caller can place elsewhere, instead of
    /// failing part way through the create.
    fn require_room(&self) -> Result<(), VolumeError> {
        if self.store_readiness().has_room() {
            Ok(())
        } else {
            Err(VolumeError::Capacity(
                "the volume store has no room for another volume",
            ))
        }
    }

    /// What this store answers a readiness read with: the facts `require_room` and the
    /// encryption check of an attach decide on, read the same way.
    pub(in crate::volume::store) fn store_readiness(&self) -> crate::volume::StoreReadiness {
        crate::volume::StoreReadiness {
            encrypted: self.encrypted,
            free_bytes: free_bytes(&self.root),
            reserve_bytes: self.reserve,
        }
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
        self.write_sidecar(&VolumeSidecar {
            state: VolumeState::Detached,
            ..sidecar.clone()
        })?;
        // The file and its filesystem are created here, so the repair below runs on a real
        // ext4 filesystem rather than on a path that does not exist yet.
        self.make(volume, file, sidecar.size_class_gib)?;
        self.transition(VolumeRecordKind::CreateEnd, volume)?;
        Ok(())
    }

    /// Creates the volume's file and filesystem at the class it was admitted with.
    ///
    /// A refusal here is a volume that does not exist: the create is taken back whole, so a later
    /// attach retries rather than inheriting a half-created volume.
    fn make(&self, volume: VolumeId, file: &Path, class_gib: u32) -> Result<(), VolumeError> {
        let bytes = u64::from(class_gib) * GIB;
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

/// The bytes an unprivileged writer may still use on the filesystem holding `path`.
#[cfg(target_os = "linux")]
#[allow(
    unsafe_code,
    reason = "statvfs is the one way to read a filesystem's free space"
)]
fn free_bytes(path: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt as _;

    let name = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut stats = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: `name` is a NUL-terminated path and `stats` is a buffer `statvfs` fills on success.
    if unsafe { libc::statvfs(name.as_ptr(), stats.as_mut_ptr()) } != 0 {
        return None;
    }
    // SAFETY: `statvfs` returned 0, so it initialized `stats`.
    let stats = unsafe { stats.assume_init() };
    stats.f_bavail.checked_mul(stats.f_frsize)
}

/// No host this store serves volumes on runs another system, so the reserve is not measured.
#[cfg(not(target_os = "linux"))]
const fn free_bytes(_path: &Path) -> Option<u64> {
    None
}
