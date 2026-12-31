//! A sandbox's, and a tenant's, share of the facade pool on the public runner.
//!
//! A command, a file call, a terminal call and a stop each wait for the one turn at their
//! sandbox's machine, and hold a pooled facade while they wait. An inspection, a pause, a resume,
//! a checkpoint, a tunnel's dial and an egress open or close take no turn, but each asks the
//! machine's host, which answers one request at a time: behind a running command they wait just
//! as long, holding a facade just the same. The runner leases from the pool the loopback
//! listener leases from, so it counts all of those calls against the listener's own
//! [`TurnAdmission`](crate::admission::TurnAdmission): without that, one long command and enough
//! file reads, or pauses, behind it at one sandbox would hold every facade on the host, and
//! every other tenant, the reaper and the egress sweep would be refused.
//!
//! A destroy a caller asks for waits for that turn too, for at most
//! [`crate::local::TERMINATION_TURN_WAIT`], and is counted as the listener counts one: among its
//! tenant's places for destroys, apart from stops and the work it ends.
//!
//! A create, a restore and a fork start a machine, and take one of the runner's own places for
//! creates instead: see [`Runner::starting`]. A create that also runs a command holds a facade
//! for as long as the command runs, so it takes a place of its tenant's as well.
//!
//! The reaper and the egress sweep are the runner's own work and take no tenant's place. The
//! reaper destroys one sandbox at a time, so it holds one facade at most. The sweep holds at
//! most a fixed number of facades, and no more than a fixed few of them for one tenant's
//! sandboxes: see `egress/sweep.rs`.

use std::sync::Arc;

use soma::InstanceId;

use crate::{
    admission::TurnUse,
    envelope::ApiError,
    http::{request::Request, server::admit::turn_use},
    route::resolve,
    runner::{backend::Backend, keys::Principal, public_wire::PlatformError, sandboxes::Held},
};

use super::{Runner, RunnerResponse};

/// How long a caller refused for its sandbox's share is told to wait: about one short call.
const SANDBOX_RETRY_MS: u64 = 200;
/// How long a caller refused for its tenant's share is told to wait.
const TENANT_RETRY_MS: u64 = 1_000;

impl Runner {
    /// The backend one turn-taking call of `principal`'s tenant at `instance` is made on, or the
    /// refusal it is answered with before any facade is leased.
    ///
    /// Every facade call of the request goes through the backend this returns, which is what
    /// holds the places: see [`Backend::admitted`].
    pub(super) fn admitted(
        &self,
        principal: &Principal,
        instance: &InstanceId,
        turn_use: TurnUse,
    ) -> Result<Backend, Box<RunnerResponse>> {
        self.backend
            .admitted(&principal.key.tenant_id, instance, turn_use)
            .map_err(|busy| Box::new(RunnerResponse::platform(&over_share(&busy))))
    }

    /// [`Self::admitted`] for a call on a sandbox the request holds: the hold goes with the
    /// places, so it too lasts until the call has ended and not until its request has.
    pub(super) fn admitted_holding(
        &self,
        principal: &Principal,
        held: Held,
        instance: &InstanceId,
        turn_use: TurnUse,
    ) -> Result<Backend, Box<RunnerResponse>> {
        self.admitted(principal, instance, turn_use)
            .map(|backend| backend.holding(held))
    }

    /// The backend a request that starts a machine makes its calls on, or `None` when the runner
    /// already starts as many as it may.
    ///
    /// The place belongs to the calls and not to the request, so there is no permit for a
    /// request to drop while its launch is still running: see [`Backend::starting`].
    pub(super) fn starting(&self) -> Option<Backend> {
        let place = Arc::clone(&self.admission).try_acquire_owned().ok()?;
        Some(self.backend.starting(place))
    }

    /// `backend` with one of the tenant's places taken as well, for a create that goes on to run
    /// a command on the machine it started.
    pub(super) fn running_on(
        backend: &Backend,
        principal: &Principal,
        instance: &InstanceId,
    ) -> Result<Backend, Box<RunnerResponse>> {
        backend
            .admitted(&principal.key.tenant_id, instance, TurnUse::Work)
            .map_err(|busy| Box::new(RunnerResponse::platform(&over_share(&busy))))
    }

    /// The backend a request for the loopback handler is served on: one with a place taken when
    /// the listener would take one for the same request, and the runner's own otherwise.
    pub(super) fn admitted_for(
        &self,
        principal: &Principal,
        held: Held,
        request: &Request,
    ) -> Result<Backend, Box<RunnerResponse>> {
        match resolve(request).ok().as_ref().and_then(turn_use) {
            Some((instance, turn_use)) => {
                self.admitted_holding(principal, held, instance, turn_use)
            }
            None => Ok(self.backend.clone().holding(held)),
        }
    }
}

/// The platform error for a call over its sandbox's share (`429`) or its tenant's (`503` on the
/// loopback listener).
///
/// Both are `429` here, as every admission refusal of the runner is. Neither is `runtime_busy`
/// with `Retry-After: 0`, which tells the SDK to try the next runner at once: the sandbox lives
/// on this one, so the call would only come straight back.
fn over_share(busy: &ApiError) -> PlatformError {
    if busy.status() == 429 {
        PlatformError::new(
            429,
            "SANDBOX_BUSY",
            "this sandbox already has as many calls waiting for it as it may; retry when one ends",
            true,
        )
        .with_retry_after_ms(SANDBOX_RETRY_MS)
    } else {
        PlatformError::new(
            429,
            "TENANT_BUSY",
            "this tenant already has as many calls in flight on this runner as it may; retry \
             when one ends",
            true,
        )
        .with_retry_after_ms(TENANT_RETRY_MS)
    }
}

#[cfg(test)]
#[path = "turn_tests.rs"]
mod tests;
