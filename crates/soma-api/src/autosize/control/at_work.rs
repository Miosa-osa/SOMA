//! The readings that are not finished, one at most for each sandbox.

use std::collections::BTreeSet;
use std::sync::{Mutex, PoisonError};

/// The sandboxes whose reading is not finished.
static AT_WORK: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

/// One sandbox's reading, until dropped.
pub(in crate::autosize) struct AtWork(pub(super) String);

impl AtWork {
    /// Nothing while the last reading of the same sandbox is not finished.
    pub(super) fn begin(instance: &str) -> Option<Self> {
        at_work()
            .insert(instance.to_owned())
            .then(|| Self(instance.to_owned()))
    }

    /// Whether a reading of the sandbox is not finished, so that it may still make a change.
    pub(in crate::autosize) fn is_held(instance: &str) -> bool {
        at_work().contains(instance)
    }
}

impl Drop for AtWork {
    fn drop(&mut self) {
        at_work().remove(&self.0);
    }
}

fn at_work() -> std::sync::MutexGuard<'static, BTreeSet<String>> {
    AT_WORK.lock().unwrap_or_else(PoisonError::into_inner)
}
