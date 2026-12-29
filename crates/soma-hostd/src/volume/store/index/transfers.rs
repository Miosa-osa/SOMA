//! In-flight checkpoint copy and workspace restore guards registered in the volume store index.

use std::sync::{Arc, PoisonError};

use super::{DirectoryVolumes, Turn, VolumeError};
use crate::{InstanceId, OperationId, VolumeId};

impl Turn<'_> {
    /// Keeps every copy under way for the restore `operation` of `instance` from being staged.
    ///
    /// A copy goes on after its worker died, and nothing on the volume shows it to a reversal.
    pub(in super::super) fn settle_copies(&mut self, instance: InstanceId, operation: OperationId) {
        let settled = (instance, operation);
        self.index.restores.retain(|restore| **restore != settled);
    }
}

/// One copy of a checkpoint that is being made, until this is dropped.
pub(in super::super) struct Copy<'a> {
    store: &'a DirectoryVolumes,
    copy: (VolumeId, InstanceId),
}

impl Drop for Copy<'_> {
    fn drop(&mut self) {
        let mut index = self
            .store
            .index
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        // A repeated request can be making the same copy.
        if let Some(made) = index.copies.iter().position(|copy| *copy == self.copy) {
            index.copies.swap_remove(made);
        }
    }
}

/// One replacement disk that is being copied for a restore, until this is dropped.
pub(in super::super) struct Restaging<'a> {
    store: &'a DirectoryVolumes,
    restore: Arc<(InstanceId, OperationId)>,
}

impl Restaging<'_> {
    /// Refuses once the restore was settled: its caller was told that nothing is staged.
    pub(in super::super) fn require_unsettled(&self, turn: &Turn<'_>) -> Result<(), VolumeError> {
        let held = |restore| Arc::ptr_eq(restore, &self.restore);
        if turn.index.restores.iter().any(held) {
            Ok(())
        } else {
            Err(VolumeError::ChangedIntent)
        }
    }
}

impl Drop for Restaging<'_> {
    fn drop(&mut self) {
        let mut index = self
            .store
            .index
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        index
            .restores
            .retain(|restore| !Arc::ptr_eq(restore, &self.restore));
    }
}

impl DirectoryVolumes {
    /// Says that a restore of `instance` is about to copy its replacement disk, so that settling
    /// it meanwhile reaches that copy.
    pub(in super::super) fn restaging(
        &self,
        instance: InstanceId,
        operation: OperationId,
    ) -> Result<Restaging<'_>, VolumeError> {
        let restore = Arc::new((instance, operation));
        self.lock_index()?.restores.push(Arc::clone(&restore));
        Ok(Restaging {
            store: self,
            restore,
        })
    }

    /// Says that a checkpoint is being copied to `volume` for `instance`, before anything is waited
    /// for, so that nobody is told meanwhile that there will be no such volume.
    pub(in super::super) fn copying(
        &self,
        volume: VolumeId,
        instance: InstanceId,
    ) -> Result<Copy<'_>, VolumeError> {
        let copy = (volume, instance);
        self.lock_index()?.copies.push(copy);
        Ok(Copy { store: self, copy })
    }
}
