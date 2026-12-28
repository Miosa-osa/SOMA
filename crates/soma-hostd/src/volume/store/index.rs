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
//! A tool is given no deadline, because one stopped half way through a repair can leave the
//! filesystem worse than it found it. Its waiters have one: they are refused as busy, having
//! changed nothing, and do not hold a connection each for as long as a tool hangs.

use std::{
    collections::BTreeMap,
    ops::{Deref, DerefMut},
    path::Path,
    sync::{Arc, MutexGuard, PoisonError},
    time::Duration,
};

use super::{DirectoryVolumes, RepairReceipt, VolumeError, VolumeSidecar, serve::refusal};
use crate::{InstanceId, OperationId, VolumeId, volume::tool::no_tool_starting};

/// The longest a request waits for a check of a volume it names, and for its turn at the root's
/// room.
pub(super) const PATIENCE: Duration = Duration::from_secs(60);

/// Every volume the store holds, and the ones a filesystem tool works on.
pub(super) struct Index {
    volumes: BTreeMap<VolumeId, VolumeSidecar>,
    /// Each volume being checked, with the Instance it is checked for: a volume that is created or
    /// taken over is recorded under that Instance only once its check passed.
    checks: Vec<(VolumeId, InstanceId)>,
    /// Each volume a checkpoint is being copied to, with the Instance it is for. It is in the index
    /// only once the copy is whole, which can take minutes and does not need the client any more.
    copies: Vec<(VolumeId, InstanceId)>,
    /// Each restore whose replacement disk is being copied, which nothing on the volume shows yet.
    /// One that is settled meanwhile is taken out, and its copy is then thrown away.
    restores: Vec<Arc<(InstanceId, OperationId)>>,
    /// Whether a request has the turn at the root's room; see [`super::room`].
    pub(super) measuring: bool,
    /// The bytes the copies under way may yet write to the root.
    pub(super) promised: u64,
}

impl Index {
    pub(super) const fn new(volumes: BTreeMap<VolumeId, VolumeSidecar>) -> Self {
        Self {
            volumes,
            checks: Vec::new(),
            copies: Vec::new(),
            restores: Vec::new(),
            measuring: false,
            promised: 0,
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
    /// Refuses as busy when the volume that was not found is one a checkpoint is being copied to.
    ///
    /// It will be found once the copy is whole, and a caller told that there is none forgets whose
    /// it is.
    pub(super) fn none_is_coming(
        &self,
        sought: impl Fn(VolumeId, InstanceId) -> bool,
    ) -> Result<(), VolumeError> {
        let coming = |&(volume, instance): &(VolumeId, InstanceId)| sought(volume, instance);
        if self.index.copies.iter().any(coming) {
            return Err(VolumeError::Busy(
                "a checkpoint is being copied to the volume",
            ));
        }
        Ok(())
    }

    /// Keeps every copy under way for the restore `operation` of `instance` from being staged.
    ///
    /// A copy goes on after its worker died, and nothing on the volume shows it to a reversal.
    #[cfg(target_os = "linux")]
    pub(super) fn settle_copies(&mut self, instance: InstanceId, operation: OperationId) {
        let settled = (instance, operation);
        self.index.restores.retain(|restore| **restore != settled);
    }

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
        self.store.ended.notify_all();
    }
}

/// One copy of a checkpoint that is being made, until this is dropped.
#[cfg(target_os = "linux")]
pub(super) struct Copy<'a> {
    store: &'a DirectoryVolumes,
    copy: (VolumeId, InstanceId),
}

#[cfg(target_os = "linux")]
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
#[cfg(target_os = "linux")]
pub(super) struct Restaging<'a> {
    store: &'a DirectoryVolumes,
    restore: Arc<(InstanceId, OperationId)>,
}

#[cfg(target_os = "linux")]
impl Restaging<'_> {
    /// Refuses once the restore was settled: its caller was told that nothing is staged.
    pub(super) fn require_unsettled(&self, turn: &Turn<'_>) -> Result<(), VolumeError> {
        let held = |restore| Arc::ptr_eq(restore, &self.restore);
        if turn.index.restores.iter().any(held) {
            Ok(())
        } else {
            Err(VolumeError::ChangedIntent)
        }
    }
}

#[cfg(target_os = "linux")]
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
    #[cfg(target_os = "linux")]
    pub(super) fn restaging(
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
    #[cfg(target_os = "linux")]
    pub(super) fn copying(
        &self,
        volume: VolumeId,
        instance: InstanceId,
    ) -> Result<Copy<'_>, VolumeError> {
        let copy = (volume, instance);
        self.lock_index()?.copies.push(copy);
        Ok(Copy { store: self, copy })
    }

    /// The index, once none of `volumes` and no volume of one of `instances` is being checked.
    pub(super) fn turn(
        &self,
        volumes: &[VolumeId],
        instances: &[InstanceId],
    ) -> Result<Turn<'_>, VolumeError> {
        let index = self.wait_while(
            |index| index.checked(volumes, instances),
            "a check of the volume has not ended",
        )?;
        Ok(Turn {
            index,
            _no_tool: no_tool_starting(),
        })
    }

    /// The index once `held` no longer says so, or a refusal as busy when that takes too long.
    pub(super) fn wait_while(
        &self,
        held: impl Fn(&Index) -> bool,
        busy: &'static str,
    ) -> Result<MutexGuard<'_, Index>, VolumeError> {
        let (index, waited) = self
            .ended
            .wait_timeout_while(self.lock_index()?, self.patience, |index| held(index))
            .map_err(|_| VolumeError::Ledger("state lock"))?;
        if waited.timed_out() {
            return Err(VolumeError::Busy(busy));
        }
        Ok(index)
    }

    /// The index whatever is being checked, for the request that checks.
    pub(super) fn lock_index(&self) -> Result<MutexGuard<'_, Index>, VolumeError> {
        self.index
            .lock()
            .map_err(|_| VolumeError::Ledger("state lock"))
    }
}
