//! The background workers that keep the pool of prepared bundles at its target.

use std::{sync::atomic::Ordering, time::Duration};

use super::{State, claim::fresh_id};

/// Pool depth under which a worker builds even while the request path is busy, because a
/// claim that finds the pool empty builds a bundle inline and that is slower than contention.
const LOW_WATER: usize = 8;
/// How long a worker backs off after a failed preparation before it tries again.
const PREPARE_BACKOFF: Duration = Duration::from_secs(1);

impl State {
    /// Tells every background thread to end. `serve` joins them all, so without this a broker that
    /// cannot go on would be a live process that answers nobody.
    pub(super) fn stop(&self) {
        self.stopping.store(true, Ordering::Release);
        // Taken and dropped so a worker between its check and its wait is woken.
        drop(self.pool());
        self.refill.notify_all();
    }
}

/// Keeps the pool at its target by building bundles outside every lock, until the daemon stops.
pub(super) fn prepare_worker(state: &State) {
    loop {
        {
            let mut pool = state.pool();
            loop {
                if state.stopping.load(Ordering::Acquire) {
                    return;
                }
                let held = pool.len() + state.building.load(Ordering::Acquire);
                if held < state.target {
                    state.building.fetch_add(1, Ordering::AcqRel);
                    break;
                }
                pool = state
                    .refill
                    .wait(pool)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
            }
        }
        if state.pool().len() >= LOW_WATER.min(state.target) {
            state.traffic.wait_quiet(Duration::from_secs(5));
        }
        let built = fresh_id(&state.broker).and_then(|id| state.broker.prepare(id));
        state.building.fetch_sub(1, Ordering::AcqRel);
        match built {
            Ok(bundle) => {
                state.pool().push_back(bundle);
                state.refill.notify_all();
            }
            // A full lease pool or a failing kernel call is retried rather than spun on.
            Err(_) => {
                if !state.pause(PREPARE_BACKOFF) {
                    return;
                }
            }
        }
    }
}
