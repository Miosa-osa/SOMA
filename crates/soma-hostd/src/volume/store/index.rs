//! The store's index, and whose turn it is on each volume.
//!
//! The index is one mutex over every volume, so nothing that can take long runs under it: a check
//! of one tenant's filesystem would hold up a request for every other volume of the host.
//! A request that checks or makes a filesystem takes its volume and its Instance out with a
//! [`Check`] and lets the index go. Every other request takes its [`Turn`] by naming the volumes
//! and the Instances it is about, and waits while one of them is checked, reads included, so what
//! it then sees is what the check left.
//! A check's holder waits for another's only to create a volume, and the create it waits for waits
//! for no check, so no two of them wait on each other.

use std::{
    collections::BTreeMap,
    ops::{Deref, DerefMut},
    path::Path,
    sync::{MutexGuard, PoisonError},
};

use super::{DirectoryVolumes, RepairReceipt, VolumeError, VolumeSidecar, serve::refusal};
use crate::{InstanceId, VolumeId, volume::tool::no_tool_starting};

/// Every volume the store holds, and the ones a filesystem tool works on.
pub(super) struct Index {
    volumes: BTreeMap<VolumeId, VolumeSidecar>,
    /// Each volume being checked, with the Instance it is checked for: a volume that is created or
    /// taken over is recorded under that Instance only once its check passed.
    checks: Vec<(VolumeId, InstanceId)>,
}

impl Index {
    pub(super) const fn new(volumes: BTreeMap<VolumeId, VolumeSidecar>) -> Self {
        Self {
            volumes,
            checks: Vec::new(),
        }
    }

    fn checked(&self, volumes: &[VolumeId], instances: &[InstanceId]) -> bool {
        self.checks.iter().any(|(volume, instance)| {
            volumes.contains(volume)
                || instances.contains(instance)
                || self
                    .volumes
                    .get(volume)
                    .is_some_and(|sidecar| instances.contains(&sidecar.instance))
        })
    }
}

/// The index, held by a request none of whose volumes is being checked.
///
/// No filesystem tool is being started while it is held, so a file lock taken or given back under
/// it is not kept by a child that has yet to replace this process's image.
pub(super) struct Turn<'a> {
    index: MutexGuard<'a, Index>,
    _no_tool: MutexGuard<'static, ()>,
}

impl Deref for Turn<'_> {
    type Target = BTreeMap<VolumeId, VolumeSidecar>;

    fn deref(&self) -> &Self::Target {
        &self.index.volumes
    }
}

impl DerefMut for Turn<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.index.volumes
    }
}

impl Turn<'_> {
    /// Keeps `volume` and `instance` for this request, and lets the index go to the others.
    pub(super) fn check(
        mut self,
        store: &DirectoryVolumes,
        volume: VolumeId,
        instance: InstanceId,
    ) -> Check<'_> {
        self.index.checks.push((volume, instance));
        Check { store, volume }
    }
}

/// One volume no other request reads or changes until this is dropped.
pub(super) struct Check<'a> {
    store: &'a DirectoryVolumes,
    volume: VolumeId,
}

impl Check<'_> {
    /// Checks and repairs the volume's filesystem, however long that takes.
    pub(super) fn repair(&self, file: &Path) -> Result<RepairReceipt, VolumeError> {
        let receipt = self.store.repairs.repair(self.volume, file);
        if receipt.is_usable() {
            Ok(receipt)
        } else {
            Err(refusal(receipt.outcome))
        }
    }

    /// Puts what the volume now is in the index.
    pub(super) fn record(&self, sidecar: VolumeSidecar) -> Result<(), VolumeError> {
        self.store
            .lock_index()?
            .volumes
            .insert(self.volume, sidecar);
        Ok(())
    }
}

impl Drop for Check<'_> {
    fn drop(&mut self) {
        // Also past a poisoned lock: a waiter has to be woken to be told.
        let mut index = self
            .store
            .index
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        index.checks.retain(|(volume, _)| *volume != self.volume);
        drop(index);
        self.store.checked.notify_all();
    }
}

impl DirectoryVolumes {
    /// The index, once none of `volumes` and no volume of one of `instances` is being checked.
    pub(super) fn turn(
        &self,
        volumes: &[VolumeId],
        instances: &[InstanceId],
    ) -> Result<Turn<'_>, VolumeError> {
        let index = self
            .checked
            .wait_while(self.lock_index()?, |index| {
                index.checked(volumes, instances)
            })
            .map_err(|_| VolumeError::Ledger("state lock"))?;
        Ok(Turn {
            index,
            _no_tool: no_tool_starting(),
        })
    }

    /// The index whatever is being checked, for the request that checks.
    pub(super) fn lock_index(&self) -> Result<MutexGuard<'_, Index>, VolumeError> {
        self.index
            .lock()
            .map_err(|_| VolumeError::Ledger("state lock"))
    }
}
