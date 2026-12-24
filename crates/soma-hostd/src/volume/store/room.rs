//! The free space of the volume root, and what is admitted on it.
//!
//! Volumes are sparse, so a new one takes little at first, but its filesystem is written at once
//! and every volume the root already holds grows into the same free space. So the root keeps a
//! reserve, and a create or a copy that would start below it answers a capacity refusal the caller
//! can place elsewhere, instead of failing part way through.
//!
//! One request at a time measures the room. A create keeps that turn until its filesystem has
//! taken its part. A copy can take minutes, so it gives the turn back at once and leaves a promise
//! of the bytes it may write, which every later measurement takes off what is free. Until the copy
//! has ended, what it has written counts twice, so a full root refuses too early and never too
//! late.

use std::{path::Path, sync::PoisonError};

use super::{DirectoryVolumes, VolumeError};
use crate::volume::StoreReadiness;

/// Free bytes the volume root keeps for the volumes it already holds.
pub(super) const VOLUME_ROOT_RESERVE: u64 = 1 << 30;

/// The turn at the root's room, given back when this is dropped.
pub(super) struct Measuring<'a>(&'a DirectoryVolumes);

impl Drop for Measuring<'_> {
    fn drop(&mut self) {
        // Also past a poisoned lock: a waiter has to be woken to be told.
        let mut index = self.0.index.lock().unwrap_or_else(PoisonError::into_inner);
        index.measuring = false;
        drop(index);
        self.0.ended.notify_all();
    }
}

impl DirectoryVolumes {
    /// Admits a new volume on a root that has its reserve free, and keeps the next one waiting
    /// until what this answers is dropped.
    ///
    /// # Errors
    ///
    /// Returns [`VolumeError::Capacity`] below the reserve, and [`VolumeError::Busy`] when the
    /// request before this one does not end in time.
    pub(super) fn require_room(&self) -> Result<Measuring<'_>, VolumeError> {
        let mut index = self.wait_while(
            |index| index.measuring,
            "another volume is still being created",
        )?;
        index.measuring = true;
        drop(index);
        let turn = Measuring(self);
        if self.store_readiness().has_room() {
            Ok(turn)
        } else {
            Err(VolumeError::Capacity(
                "the volume store has no room for another volume",
            ))
        }
    }

    /// What this store answers a readiness read with: the facts `require_room` and the
    /// encryption check of an attach decide on, read the same way.
    pub(super) fn store_readiness(&self) -> StoreReadiness {
        // Read before the free space: a copy that ends between the two is then counted twice and
        // not left out.
        let promised = self
            .index
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .promised;
        StoreReadiness {
            encrypted: self.encrypted,
            free_bytes: free_bytes(&self.root).map(|free| free.saturating_sub(promised)),
            reserve_bytes: self.reserve,
        }
    }
}

/// Bytes one copy may write to the root, until this is dropped.
#[cfg(target_os = "linux")]
pub(super) struct Promise<'a> {
    store: &'a DirectoryVolumes,
    bytes: u64,
}

#[cfg(target_os = "linux")]
impl Drop for Promise<'_> {
    fn drop(&mut self) {
        let mut index = self
            .store
            .index
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        index.promised = index.promised.saturating_sub(self.bytes);
    }
}

#[cfg(target_os = "linux")]
impl DirectoryVolumes {
    /// Admits a copy that writes at most `bytes` when the root still has its reserve after it.
    ///
    /// # Errors
    ///
    /// As [`Self::require_room`].
    pub(super) fn promise_room(&self, bytes: u64) -> Result<Promise<'_>, VolumeError> {
        const FULL: VolumeError =
            VolumeError::Capacity("the volume store has no room for the copy");
        let _turn = self.require_room()?;
        let StoreReadiness {
            free_bytes,
            reserve_bytes,
            ..
        } = self.store_readiness();
        if free_bytes.is_some_and(|free| free.saturating_sub(reserve_bytes) < bytes) {
            return Err(FULL);
        }
        let mut index = self.lock_index()?;
        index.promised = index.promised.checked_add(bytes).ok_or(FULL)?;
        drop(index);
        Ok(Promise { store: self, bytes })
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
