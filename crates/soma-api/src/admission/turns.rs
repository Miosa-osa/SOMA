//! A bound on how much of the facade pool one sandbox, and one tenant, may hold at once.
//!
//! A command, a filesystem call and a terminal call each wait for the one turn at their sandbox's
//! machine, and hold a pooled facade while they wait. Without a bound, one long command and enough
//! requests behind it at the same sandbox hold every facade, and every other tenant is refused.
//! Only these routes are counted, so a stop or a destroy of a sandbox that is this busy is always
//! let through to end it.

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

/// How many turn-taking requests may be in flight, shared by every connection thread.
#[derive(Clone, Debug)]
pub struct TurnAdmission {
    per_sandbox: usize,
    per_tenant: usize,
    in_flight: Arc<Mutex<HashMap<String, usize>>>,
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
    /// One sandbox always leaves a facade to the others, unless the pool has only one.
    #[must_use]
    pub fn for_workers(workers: usize) -> Self {
        Self {
            per_sandbox: (workers / 8)
                .max(SANDBOX_FLOOR)
                .min(workers.saturating_sub(1).max(1)),
            per_tenant: (workers - workers / 4).max(1),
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
    /// Returns a retryable `429 sandbox_busy` when the sandbox has as many requests as it may, and
    /// a retryable `503 runtime_busy` when the tenant has.
    pub fn try_admit(
        &self,
        tenant: &TenantId,
        instance: &InstanceId,
    ) -> Result<TurnPermit, ApiError> {
        // A tenant name never holds a slash, so the two kinds of key cannot meet.
        let sandbox = format!("{}/{}", tenant.as_str(), instance.as_str());
        let mut keys = vec![(sandbox, self.per_sandbox, SANDBOX_BUSY)];
        if !tenant.is_platform() {
            keys.push((tenant.as_str().to_owned(), self.per_tenant, TENANT_BUSY));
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

fn lock(in_flight: &Mutex<HashMap<String, usize>>) -> MutexGuard<'_, HashMap<String, usize>> {
    in_flight.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One admitted request. Dropping it frees its places.
#[derive(Debug)]
pub struct TurnPermit {
    keys: Vec<String>,
    in_flight: Arc<Mutex<HashMap<String, usize>>>,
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
