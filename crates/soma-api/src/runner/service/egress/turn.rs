//! The one turn at a sandbox's egress: who may change it, and the record of it, right now.
//!
//! An open, a close and the sweep each ask the host and then write down what it answered. Two of
//! them interleaved can leave the record and the host disagreeing: a sweep's deny answered after
//! an open recorded a new window would forget that window while the host holds it open, with
//! nothing left on record to close it. So each takes the sandbox's turn first and holds it across
//! the host call and the record of its answer.
//!
//! The turn is carried into the blocking call that asks the host, not held by the request. A
//! caller that goes away leaves its call running to its end, and the turn is given back only
//! then, so going away never lets a second change in beside the first.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use tokio::sync::{Mutex as Waited, OwnedMutexGuard};

use crate::runner::ids::SandboxId;

type Held = HashMap<SandboxId, Arc<Waited<()>>>;

/// The egress turns of one runner's sandboxes.
#[derive(Debug, Default)]
pub struct EgressTurns {
    held: Mutex<Held>,
}

/// One sandbox's egress turn, until dropped.
#[derive(Debug)]
pub struct EgressTurn {
    turns: Arc<EgressTurns>,
    id: SandboxId,
    guard: Option<OwnedMutexGuard<()>>,
}

impl EgressTurns {
    fn lock(&self) -> MutexGuard<'_, Held> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn of(&self, id: &SandboxId) -> Arc<Waited<()>> {
        Arc::clone(self.lock().entry(id.clone()).or_default())
    }

    /// Waits for the sandbox's turn. Nothing is held while waiting.
    pub async fn take(self: &Arc<Self>, id: &SandboxId) -> EgressTurn {
        let guard = self.of(id).lock_owned().await;
        self.taken(id, guard)
    }

    /// Takes the sandbox's turn when no other change holds it.
    #[must_use]
    pub fn try_take(self: &Arc<Self>, id: &SandboxId) -> Option<EgressTurn> {
        let guard = self.of(id).try_lock_owned().ok()?;
        Some(self.taken(id, guard))
    }

    fn taken(self: &Arc<Self>, id: &SandboxId, guard: OwnedMutexGuard<()>) -> EgressTurn {
        EgressTurn {
            turns: Arc::clone(self),
            id: id.clone(),
            guard: Some(guard),
        }
    }

    /// Forgets the turns nobody holds or waits for, which a waiter that gave up leaves behind.
    pub fn prune(&self) {
        self.lock().retain(|_, turn| Arc::strong_count(turn) > 1);
    }

    /// How many sandboxes have a turn on record, held or not.
    #[cfg(test)]
    pub(crate) fn recorded(&self) -> usize {
        self.lock().len()
    }
}

impl Drop for EgressTurn {
    fn drop(&mut self) {
        let mut held = self.turns.lock();
        // The table's own reference and this guard's: nobody else holds the turn or waits for
        // it, and nobody can start to while the table is locked, so the entry goes with it.
        if let Some(guard) = self.guard.take() {
            if Arc::strong_count(OwnedMutexGuard::mutex(&guard)) <= 2 {
                held.remove(&self.id);
            }
            drop(guard);
        }
    }
}
