use std::{
    fmt::Write as _,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use sha2::{Digest, Sha256};
use soma::{FileCaller, InstanceId};
use tokio::sync::OwnedSemaphorePermit;

use crate::{
    admission::{
        CreateAdmission, TerminalWaits, TurnAdmission, TurnPermit, TurnUse, WindowClosers,
    },
    envelope::ApiError,
    facade::SandboxFacade,
    runner::sandboxes::Held,
    tenant::{MAX_TENANT_BYTES, identify},
};

/// Opens one facade for one request: in production a lease from the preopened pool the loopback
/// service also draws from, in tests a fake.
pub type FacadeOpener =
    Arc<dyn Fn() -> Result<Box<dyn SandboxFacade>, ApiError> + Send + Sync + 'static>;

/// The facade could not be leased within its bounded wait.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Busy;

/// What one facade call cost, split the way `Server-Timing` reports it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CallTiming {
    /// Waiting for a facade lease.
    pub pool: Duration,
    /// The facade call itself.
    pub exec: Duration,
}

/// Runs blocking facade calls off the asynchronous workers.
///
/// Every facade call is a blocking call into the local runtime, so each runs on the blocking
/// pool and holds its lease only for that call, exactly as one loopback request does.
#[derive(Clone)]
pub struct Backend {
    opener: FacadeOpener,
    terminal_waits: TerminalWaits,
    turns: TurnAdmission,
    /// The place every call on this backend holds until its lease is back in the pool.
    turn: Option<Arc<TurnPermit>>,
    /// The runner's place for a create every call on this backend holds as long, when it is
    /// one that starts a machine.
    create: Option<Arc<Mutex<Option<OwnedSemaphorePermit>>>>,
    /// The hold on its sandbox every call on this backend keeps as long.
    held: Option<Arc<Held>>,
    /// The request the file calls and commands made on this backend are for.
    caller: Option<FileCaller>,
}

impl Backend {
    #[must_use]
    pub fn new(opener: FacadeOpener) -> Self {
        Self {
            opener,
            terminal_waits: TerminalWaits::default(),
            turns: TurnAdmission::default(),
            turn: None,
            create: None,
            held: None,
            caller: None,
        }
    }

    /// Counts this backend's turn-taking calls and waiting terminal reads against `admission`.
    ///
    /// The service hands over the bounds its loopback listener uses, because both surfaces lease
    /// from one pool and the bounds are on that pool. A backend left with its own bounds allows
    /// what a pool of the default size does.
    #[must_use]
    pub fn sharing(mut self, admission: &CreateAdmission) -> Self {
        self.terminal_waits = admission.terminal_waits().clone();
        self.turns = admission.turns().clone();
        self
    }

    /// This backend with one of `instance`'s places, and one of `tenant_id`'s, taken for it.
    ///
    /// A command, a file call and a terminal call each wait for the one turn at their sandbox's
    /// machine while holding a facade, and a call that asks the machine's host waits behind them
    /// the same way, so each is made on the backend this returns. The places
    /// are held by every call made on it, not by the request that asked: a call runs on to its
    /// end after its request has gone away, and its facade is leased for as long. They are given
    /// back when the last such call has returned its lease and the returned backend is dropped.
    ///
    /// # Errors
    ///
    /// Returns the listener's own refusals, without leasing anything: a retryable `429
    /// sandbox_busy` when the sandbox has as many such calls as it may, and a retryable `503
    /// runtime_busy` when the tenant has.
    pub fn admitted(
        &self,
        tenant_id: &str,
        instance: &InstanceId,
        turn_use: TurnUse,
    ) -> Result<Self, ApiError> {
        // A tenant id is whatever the control plane names it, which need not be an identity the
        // loopback service would accept. Its digest always is, and names the same tenant.
        let mut name = String::from("t");
        for byte in Sha256::digest(tenant_id.as_bytes()) {
            let _written = write!(name, "{byte:02x}");
        }
        name.truncate(MAX_TENANT_BYTES);
        let tenant = identify(Some(&name))?;
        let turn = self.turns.try_admit(&tenant, instance, turn_use)?;
        Ok(Self {
            turn: Some(Arc::new(turn)),
            ..self.clone()
        })
    }

    /// This backend holding `place`, one of the runner's places for creates.
    ///
    /// The place is held as the ones of [`Self::admitted`] are: by every call made on the
    /// backend, so a launch that outlives its request, because the request was answered early
    /// or its client went away, still counts against the limit until it ends.
    #[must_use]
    pub fn starting(&self, place: OwnedSemaphorePermit) -> Self {
        Self {
            create: Some(Arc::new(Mutex::new(Some(place)))),
            ..self.clone()
        }
    }

    /// Gives the place of [`Self::starting`] back before the call that holds it has ended, for a
    /// call that goes on with something else once the machine it started is up.
    pub fn started(&self) {
        if let Some(place) = &self.create {
            drop(place.lock().unwrap_or_else(PoisonError::into_inner).take());
        }
    }

    /// This backend holding a sandbox as [`Sandboxes::hold`](super::sandboxes::Sandboxes::hold)
    /// does.
    ///
    /// The sandbox is held by every call made on the backend, as the places are, so one whose
    /// client went away while a write or a restore still runs on it is not ended for being idle.
    #[must_use]
    pub fn holding(self, held: Held) -> Self {
        Self {
            held: Some(Arc::new(held)),
            ..self
        }
    }

    /// This backend making file calls and commands for a request that is there while `request` is.
    ///
    /// The transport drops a request's future when its client goes away, and what it was having
    /// done runs on. The future keeps `request`, so what is left of a file change, or a command that has
    /// not started, can be given up.
    #[must_use]
    pub fn asked_by(self, request: &Arc<()>) -> Self {
        let request = Arc::downgrade(request);
        Self {
            caller: Some(FileCaller::new(move || request.strong_count() == 0)),
            ..self
        }
    }

    /// This backend giving up, `wait` from now or later, a file change that still waits for its
    /// sandbox's turn while `arrived` is not set. It fails as one of a sandbox that is busy, and
    /// nothing of it was sent.
    #[must_use]
    pub fn giving_up_after(&self, wait: Duration, arrived: &Arc<AtomicBool>) -> Self {
        let arrived = Arc::clone(arrived);
        let (request, asked) = (self.caller.clone(), Instant::now());
        let gone = move || request.as_ref().is_some_and(FileCaller::is_gone);
        Self {
            caller: Some(FileCaller::new(move || {
                (asked.elapsed() >= wait && !arrived.load(Ordering::Acquire)) || gone()
            })),
            ..self.clone()
        }
    }

    pub(crate) const fn caller(&self) -> Option<&FileCaller> {
        self.caller.as_ref()
    }

    /// The bound on terminal reads that wait inside a guest while holding a facade.
    #[must_use]
    pub const fn terminal_waits(&self) -> &TerminalWaits {
        &self.terminal_waits
    }

    /// How many closes the window sweep may hold a facade for at once: a share of the pool
    /// whose bounds this backend was given, so a small pool is not all held by the sweep.
    #[must_use]
    pub const fn window_closers(&self) -> WindowClosers {
        self.turns.window_closers()
    }

    /// How many expired sandboxes the reaper may hold a facade for at once, as for the sweep.
    pub(in crate::runner) const fn reapers(&self) -> WindowClosers {
        self.turns.reapers()
    }

    /// Leases a facade, runs `call` on it, and reports where the time went.
    ///
    /// # Errors
    ///
    /// Returns [`Busy`] when no facade could be leased, or when the blocking task itself was
    /// lost, which leaves the caller in the same position: nothing ran that it can report.
    pub async fn call<R: Send + 'static>(
        &self,
        call: impl FnOnce(&mut dyn SandboxFacade) -> R + Send + 'static,
    ) -> Result<(R, CallTiming), Busy> {
        self.spawn(call).await.map_err(|_| Busy)?
    }

    /// Leases a facade and runs `call` on it, handing back the task that is running it.
    ///
    /// This is [`Self::call`] without the wait: a create that answers before its launch finishes
    /// keeps the launch's own task, so the lease is held for exactly as long as the call runs
    /// and the launch is not cancelled when the request that started it returns. Dropping the
    /// handle does not stop the call.
    #[must_use]
    pub fn spawn<R: Send + 'static>(
        &self,
        call: impl FnOnce(&mut dyn SandboxFacade) -> R + Send + 'static,
    ) -> tokio::task::JoinHandle<Result<(R, CallTiming), Busy>> {
        let opener = Arc::clone(&self.opener);
        let places = (self.turn.clone(), self.create.clone(), self.held.clone());
        let queued = Instant::now();
        tokio::task::spawn_blocking(move || {
            // Declared before the lease so that they are dropped after it on every path: a place
            // is free only once the facade it accounts for is back in the pool.
            let _places = places;
            let mut facade = opener().map_err(|_| Busy)?;
            let leased = Instant::now();
            let result = call(facade.as_mut());
            let finished = Instant::now();
            drop(facade);
            Ok((
                result,
                CallTiming {
                    pool: leased.saturating_duration_since(queued),
                    exec: finished.saturating_duration_since(leased),
                },
            ))
        })
    }

    /// Runs `call` on a facade from synchronous code, for startup work done before serving.
    ///
    /// # Errors
    ///
    /// Returns [`Busy`] when no facade could be leased.
    pub fn call_now<R>(&self, call: impl FnOnce(&mut dyn SandboxFacade) -> R) -> Result<R, Busy> {
        let mut facade = (self.opener)().map_err(|_| Busy)?;
        Ok(call(facade.as_mut()))
    }
}
