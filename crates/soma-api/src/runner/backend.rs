use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use crate::{admission::TerminalWaits, envelope::ApiError, facade::SandboxFacade};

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
}

impl Backend {
    #[must_use]
    pub fn new(opener: FacadeOpener) -> Self {
        Self {
            opener,
            terminal_waits: TerminalWaits::default(),
        }
    }

    /// Counts this backend's waiting terminal reads against `waits`.
    ///
    /// The service hands over the bound its loopback listener uses, because both surfaces lease
    /// from one pool and the bound is on that pool. A backend left with its own bound allows what
    /// a pool of the default size does.
    #[must_use]
    pub fn with_terminal_waits(mut self, waits: TerminalWaits) -> Self {
        self.terminal_waits = waits;
        self
    }

    /// The bound on terminal reads that wait inside a guest while holding a facade.
    #[must_use]
    pub const fn terminal_waits(&self) -> &TerminalWaits {
        &self.terminal_waits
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
        let queued = Instant::now();
        tokio::task::spawn_blocking(move || {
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
