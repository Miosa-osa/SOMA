//! Refusing a repeat of a suspension at once while the first is still at work here.
//!
//! Before it suspends, the handler asks the machine's host to give the sandbox its default size
//! back. A repeat would wait for that host behind the first, holding a facade meanwhile. Only
//! this service's own suspensions are known here: one another process began is refused by the
//! record the engine stages, which is read after the host has been asked.

use std::{
    collections::BTreeSet,
    sync::{Mutex, MutexGuard, PoisonError},
};

use soma::{InstanceId, OperationId};

/// The suspensions at work in this service, by operation and sandbox.
static SUSPENDING: Mutex<BTreeSet<(String, String)>> = Mutex::new(BTreeSet::new());

/// One suspension at work, until dropped.
pub(super) struct Suspending((String, String));

impl Suspending {
    fn table() -> MutexGuard<'static, BTreeSet<(String, String)>> {
        SUSPENDING.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Nothing while the same request is at work.
    pub(super) fn begin(operation: &OperationId, instance: &InstanceId) -> Option<Self> {
        let key = (operation.as_str().to_owned(), instance.as_str().to_owned());
        let begun = Self::table().insert(key.clone());
        // Built only for the one that begins: dropped, it would end the one at work.
        begun.then(|| Self(key))
    }
}

impl Drop for Suspending {
    fn drop(&mut self) {
        Self::table().remove(&self.0);
    }
}
