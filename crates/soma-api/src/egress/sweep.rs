//! The sweep that closes egress windows: all of them once after a restart, then each as it
//! runs out.
//!
//! Each close runs on a worker of its own, on a facade of its own, and the workers are bounded.
//! A machine host that does not answer holds one worker for as long as the control call waits,
//! so closing one sandbox's window does not wait on another sandbox's host. A window the host
//! did not confirm is tried again after the windows not yet tried, on fewer workers, and no
//! sooner than a sweep interval after its last close was started, however often it is looked at.

use std::{
    collections::{HashMap, HashSet},
    io,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use soma::InstanceId;

use super::{SWEEP_INTERVAL, WINDOWS, any_due, close_due, owe_all};
use crate::facade::SandboxFacade;

/// The most windows being closed at once. Each holds a facade from the pool requests use.
const CLOSERS: usize = 4;
/// The most of them spent on windows the host did not confirm last time.
const RETRY_CLOSERS: usize = 1;
/// How often the deny after a restart is looked at while the service waits for it.
const SETTLE_POLL: Duration = Duration::from_millis(20);

type Opener = dyn Fn() -> Option<Box<dyn SandboxFacade>> + Send + Sync;

#[derive(Default)]
struct Closing {
    /// The closes in flight: whether each is a retry, and the instant of the pass that
    /// started it.
    busy: HashMap<InstanceId, (bool, Instant)>,
    /// The windows the host did not confirm closed; each was reported once.
    unconfirmed: HashSet<InstanceId>,
    /// The windows still due after a close, and when that close was started. The next one
    /// starts a sweep interval later.
    tried: HashMap<InstanceId, Instant>,
}

/// The sweep of one service. Clones share its state.
#[derive(Clone)]
pub struct Sweep {
    open: Arc<Opener>,
    closing: Arc<Mutex<Closing>>,
    listed: Arc<AtomicBool>,
}

impl Sweep {
    /// A sweep that leases its facades from `open`, one for each close. A pool too busy to
    /// lend one skips that close: a window that is due stays due.
    pub fn new(open: impl Fn() -> Option<Box<dyn SandboxFacade>> + Send + Sync + 'static) -> Self {
        Self {
            open: Arc::new(open),
            closing: Arc::default(),
            listed: Arc::default(),
        }
    }

    /// Asks every sandbox on the host to deny, and waits up to `patience` for all to answer.
    ///
    /// Called before a listener accepts a request, so that no window opened by this process is
    /// taken for one a previous process left. Answers whether the host's sandboxes were read
    /// and every one of them confirmed its egress denied. When it did not, the sandboxes left
    /// stay owed and [`Sweep::spawn`] keeps asking, which can close a window the public runner
    /// opened on one of them meanwhile.
    ///
    /// A host that can hold no window owes nothing, so this answers `true` at once there. On
    /// any other host one sandbox that never confirms keeps the caller for the whole of
    /// `patience`; it is asked again once a sweep interval meanwhile, not at every look.
    #[must_use]
    pub fn recover(&self, patience: Duration) -> bool {
        let deadline = Instant::now() + patience;
        loop {
            if self.list() {
                // Read after the listing: the listing stamps each owed deny with the instant it
                // was recorded, and an instant taken before it would find none of them due.
                self.pass(Instant::now());
                if self.settled() {
                    return true;
                }
            }
            if Instant::now() >= deadline {
                return false;
            }
            thread::sleep(SETTLE_POLL);
        }
    }

    /// Whether no close is in flight and no window is due.
    ///
    /// The closes are looked at first and the clock is read after them. A close that failed
    /// stamps its window due again before it leaves the closes in flight, so a window found
    /// with no close in flight is found due by a clock read later than that.
    fn settled(&self) -> bool {
        let idle = self.lock().busy.is_empty();
        idle && !any_due()
    }

    /// Starts the sweep on its own thread, for the life of the process.
    ///
    /// # Errors
    ///
    /// Returns the failure to start the thread.
    pub fn spawn(self) -> io::Result<thread::JoinHandle<()>> {
        thread::Builder::new()
            .name("soma-egress-sweep".to_owned())
            .spawn(move || {
                loop {
                    thread::sleep(SWEEP_INTERVAL);
                    // Expiry does not wait for the listing: a window opened since the start
                    // is closed at its time whether or not the host's sandboxes were read.
                    let _listed = self.list();
                    self.pass(Instant::now());
                }
            })
    }

    fn lock(&self) -> MutexGuard<'_, Closing> {
        self.closing.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Reads the host's sandboxes once and records each as owed a deny.
    fn list(&self) -> bool {
        if self.listed.load(Ordering::Acquire) {
            return true;
        }
        let Some(mut facade) = (self.open)() else {
            return false;
        };
        // Where no sandbox can hold a window there is none to close, and no sandbox there
        // could ever confirm a deny: owing one would hold the start for nothing.
        if facade.holds_egress_windows() {
            let Ok(listing) = facade.list() else {
                return false;
            };
            let instances = listing
                .entries()
                .iter()
                .map(|entry| entry.instance_id().clone())
                .collect::<Vec<_>>();
            owe_all(&instances);
        }
        self.listed.store(true, Ordering::Release);
        true
    }

    /// Starts a close for each window due by `now` that has none in flight, the ones not yet
    /// tried first. It does not wait for them: [`Sweep::spawn`] calls it once an interval.
    ///
    /// A window still due after a close is left alone until a sweep interval after the `now`
    /// that close was started with, so calling this more often asks no host more often.
    pub fn pass(&self, now: Instant) {
        let due = WINDOWS.expired(now);
        let mut closing = self.lock();
        closing.unconfirmed.retain(|id| due.contains(id));
        closing.tried.retain(|id, _| due.contains(id));
        let (retries, fresh): (Vec<_>, Vec<_>) = due
            .into_iter()
            .partition(|id| closing.unconfirmed.contains(id));
        let ordered = fresh
            .into_iter()
            .map(|id| (id, false))
            .chain(retries.into_iter().map(|id| (id, true)));
        for (instance_id, retry) in ordered {
            if closing.busy.len() >= CLOSERS {
                break;
            }
            let retrying = closing.busy.values().filter(|(retry, _)| *retry).count();
            let paced = closing
                .tried
                .get(&instance_id)
                .is_some_and(|tried| now.saturating_duration_since(*tried) < SWEEP_INTERVAL);
            if paced
                || closing.busy.contains_key(&instance_id)
                || (retry && retrying >= RETRY_CLOSERS)
            {
                continue;
            }
            closing.busy.insert(instance_id.clone(), (retry, now));
            let sweep = self.clone();
            let closed = instance_id.clone();
            let started = thread::Builder::new()
                .name("soma-egress-close".to_owned())
                .spawn(move || sweep.close(&closed));
            if started.is_err() {
                closing.busy.remove(&instance_id);
            }
        }
    }

    /// Closes one due window on a facade of its own and records what the host answered.
    fn close(&self, instance_id: &InstanceId) {
        let confirmed = (self.open)().and_then(|mut facade| close_due(&mut *facade, instance_id));
        let mut closing = self.lock();
        let started = closing.busy.remove(instance_id);
        if confirmed == Some(true) {
            closing.unconfirmed.remove(instance_id);
            closing.tried.remove(instance_id);
            return;
        }
        // Not confirmed, or not asked: the next close of it waits its interval.
        if let Some((_, started)) = started {
            closing.tried.insert(instance_id.clone(), started);
        }
        // Said once for each window, not once a second for as long as it is stuck.
        if confirmed == Some(false) && closing.unconfirmed.insert(instance_id.clone()) {
            eprintln!(
                "soma-api: the egress of {} could not be denied; it is possibly open and \
                 is retried",
                instance_id.as_str()
            );
        }
    }
}
