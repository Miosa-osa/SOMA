//! A bound on how much of the facade pool terminal reads may hold while they wait for output.
//!
//! A terminal read that waits holds a pooled facade for the whole wait, and a client relaying a
//! terminal asks again as soon as it is answered. Every open terminal therefore holds one facade
//! nearly all of the time, whether or not anything is being typed, and enough idle terminals on
//! different sandboxes leave no facade for a command, a create or a destroy. The per-sandbox and
//! per-tenant bounds do not see this, because each terminal is one request at its own sandbox.
//!
//! Reads up to this bound wait inside the guest, as they always have. A read beyond it is still
//! served, but the service does the waiting itself between short reads and holds a facade only
//! for each of those, so the facades past the bound stay free for everything else.

use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

/// The pool size assumed when none is given: the service's own default.
const DEFAULT_WORKERS: usize = 512;

/// How many terminal reads may wait inside a guest at once, shared by every connection thread.
#[derive(Clone, Debug)]
pub struct TerminalWaits {
    limit: usize,
    waiting: Arc<AtomicUsize>,
}

impl Default for TerminalWaits {
    fn default() -> Self {
        Self::for_workers(DEFAULT_WORKERS)
    }
}

impl TerminalWaits {
    /// Lets waiting reads hold half of a pool of `workers` facades, and one in a smaller pool.
    #[must_use]
    pub fn for_workers(workers: usize) -> Self {
        Self {
            limit: (workers / 2).max(1),
            waiting: Arc::default(),
        }
    }

    /// Takes one place for a read that will wait inside the guest, or reports that none is left.
    #[must_use]
    pub fn try_wait(&self) -> Option<WaitingRead> {
        self.waiting
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |waiting| {
                (waiting < self.limit).then_some(waiting + 1)
            })
            .ok()
            .map(|_| WaitingRead {
                waiting: Arc::clone(&self.waiting),
            })
    }
}

/// One read waiting inside a guest. Dropping it frees its place.
#[derive(Debug)]
pub struct WaitingRead {
    waiting: Arc<AtomicUsize>,
}

impl Drop for WaitingRead {
    fn drop(&mut self) {
        self.waiting.fetch_sub(1, Ordering::AcqRel);
    }
}
