//! Machines no record will end: a launch built one and then failed, or nobody was waiting for it
//! any more, and the destroy that followed failed. Its host never ends it by itself, so the reaper asks again.

use std::{collections::HashSet, sync::PoisonError};

use super::{SandboxId, Sandboxes};

impl Sandboxes {
    /// Notes that the machine of `id` is still to be destroyed.
    pub(in crate::runner) fn left_running(&self, id: &SandboxId) {
        self.lock_strays().insert(id.clone());
    }

    /// The machines still to be destroyed, for one sweep.
    pub(in crate::runner) fn strays(&self) -> Vec<SandboxId> {
        self.lock_strays().iter().cloned().collect()
    }

    /// Forgets a machine a sweep has destroyed.
    pub(in crate::runner) fn stray_gone(&self, id: &SandboxId) {
        self.lock_strays().remove(id);
    }

    /// Whether the machine of `id` is one a sweep is about to destroy, so nothing may be
    /// recorded or launched under that identity.
    pub(super) fn is_stray(&self, id: &SandboxId) -> bool {
        self.lock_strays().contains(id)
    }

    fn lock_strays(&self) -> std::sync::MutexGuard<'_, HashSet<SandboxId>> {
        self.strays.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
