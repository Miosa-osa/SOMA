//! A bound on how much of the facade pool one sandbox, and one tenant, may hold at once.
//!
//! A command, a filesystem call and a terminal call each wait for the one turn at their sandbox's
//! machine, and hold a pooled facade while they wait. Without a bound, one long command and enough
//! requests behind it at the same sandbox hold every facade, and every other tenant is refused.
//!
//! A read of one sandbox, a pause, a resume, a checkpoint, an egress change and a tunnel's dial
//! take no turn, but each asks the machine's host, which answers one request at a time. Behind a
//! running command they wait as long, on a facade as well, so they are counted as the same work.
//!
//! A stop, a suspension and a destroy wait for that turn too, for at most
//! [`crate::local::TERMINATION_TURN_WAIT`] each. They are counted apart from the work they end,
//! and a destroy apart from a stop, so a sandbox with its share of commands waiting can still be
//! stopped, and one with stops waiting behind a command can still be destroyed. Their shares are
//! small: nothing is gained by a third stop of one sandbox waiting beside two.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use soma::InstanceId;

use crate::{envelope::ApiError, tenant::TenantId};

/// The pool size assumed when none is given: the service's own default.
const DEFAULT_WORKERS: usize = 512;

/// What one sandbox may always have in flight, in a pool large enough to leave a facade over: a
/// long command or a terminal read, with file calls and terminal writes beside it.
const SANDBOX_FLOOR: usize = 4;

/// How many stops, and how many destroys, may wait at one sandbox: the one that ends it, and a
/// repeat of it from a caller that gave up on the first.
const ENDINGS_PER_SANDBOX: usize = 2;

/// What a turn-taking request is counted as.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum TurnUse {
    /// A command, a filesystem call or a terminal call, and any other call that waits for the
    /// machine's host behind one: an inspection, a pause, a resume, a checkpoint, an egress
    /// change, a tunnel's dial.
    Work,
    /// A stop or a suspension, which waits for a running command.
    Stop,
    /// A destroy, which does not.
    Destroy,
}

/// One count: a tenant's, or one sandbox's as one tenant names it, of one kind of request.
type Place = (TurnUse, String, Option<String>);

/// How many turn-taking requests may be in flight, shared by every connection thread.
#[derive(Clone, Debug)]
pub struct TurnAdmission {
    per_sandbox: usize,
    per_tenant: usize,
    endings_per_tenant: usize,
    in_flight: Arc<Mutex<HashMap<Place, usize>>>,
}

impl Default for TurnAdmission {
    fn default() -> Self {
        Self::for_workers(DEFAULT_WORKERS)
    }
}

impl TurnAdmission {
    /// Lets one sandbox hold an eighth of a pool of `workers` facades, or four when that is more,
    /// and one tenant three quarters of it across its sandboxes.
    ///
    /// One sandbox always leaves a facade to the others, unless the pool has only one. Beside
    /// that, one tenant may have a sixteenth of the pool, and at least one facade, waiting on
    /// stops and suspensions, and as much again on destroys. So in a pool of sixteen or more one
    /// tenant always leaves an eighth of it to the others.
    #[must_use]
    pub fn for_workers(workers: usize) -> Self {
        Self {
            per_sandbox: (workers / 8)
                .max(SANDBOX_FLOOR)
                .min(workers.saturating_sub(1).max(1)),
            per_tenant: (workers - workers / 4).max(1),
            endings_per_tenant: (workers / 16).max(1),
            in_flight: Arc::default(),
        }
    }

    /// Takes one place for a request of `tenant` at `instance`, without waiting.
    ///
    /// The platform acts for every tenant, so only the sandbox's bound applies to it. A sandbox is
    /// counted per tenant that names it, so no tenant learns from a refusal that a sandbox it does
    /// not own is busy, nor uses up its owner's places.
    ///
    /// # Errors
    ///
    /// Returns a retryable `429 sandbox_busy` when the sandbox has as many requests of this kind
    /// as it may, and a retryable `503 runtime_busy` when the tenant has.
    pub fn try_admit(
        &self,
        tenant: &TenantId,
        instance: &InstanceId,
        turn_use: TurnUse,
    ) -> Result<TurnPermit, ApiError> {
        let (per_sandbox, per_tenant) = match turn_use {
            TurnUse::Work => (self.per_sandbox, self.per_tenant),
            TurnUse::Stop | TurnUse::Destroy => (ENDINGS_PER_SANDBOX, self.endings_per_tenant),
        };
        let name = tenant.as_str().to_owned();
        let sandbox = (turn_use, name.clone(), Some(instance.as_str().to_owned()));
        let mut keys = vec![(sandbox, per_sandbox, SANDBOX_BUSY)];
        if !tenant.is_platform() {
            keys.push(((turn_use, name, None), per_tenant, TENANT_BUSY));
        }
        let mut in_flight = lock(&self.in_flight);
        for (key, limit, refusal) in &keys {
            if in_flight.get(key).copied().unwrap_or(0) >= *limit {
                return Err(*refusal);
            }
        }
        let keys = keys.into_iter().map(|(key, ..)| key).collect::<Vec<_>>();
        for key in &keys {
            *in_flight.entry(key.clone()).or_default() += 1;
        }
        drop(in_flight);
        Ok(TurnPermit {
            keys,
            in_flight: Arc::clone(&self.in_flight),
        })
    }
}

const SANDBOX_BUSY: ApiError = ApiError::new(
    429,
    "sandbox_busy",
    "this sandbox already has as many requests waiting for it as it may; retry when one ends",
    true,
);
const TENANT_BUSY: ApiError = ApiError::new(
    503,
    "runtime_busy",
    "this tenant already has as many requests in flight on this host as it may",
    true,
);

fn lock(in_flight: &Mutex<HashMap<Place, usize>>) -> MutexGuard<'_, HashMap<Place, usize>> {
    in_flight.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One admitted request. Dropping it frees its places.
#[derive(Debug)]
pub struct TurnPermit {
    keys: Vec<Place>,
    in_flight: Arc<Mutex<HashMap<Place, usize>>>,
}

impl Drop for TurnPermit {
    fn drop(&mut self) {
        let mut in_flight = lock(&self.in_flight);
        for key in &self.keys {
            if let Some(held) = in_flight.get_mut(key) {
                *held -= 1;
                if *held == 0 {
                    in_flight.remove(key);
                }
            }
        }
    }
}
