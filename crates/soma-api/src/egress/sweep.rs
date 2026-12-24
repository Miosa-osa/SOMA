//! The sweep that closes egress windows: all of them once after a restart, then each as it
//! runs out.
//!
//! Each close runs on a worker of its own, on a facade of its own, and the workers are bounded:
//! [`CLOSERS`] at once. A machine host that does not answer holds one worker for as long as the
//! control call waits. A sandbox whose close held its worker longer than [`SLOW_AFTER`] is
//! known to be slow for [`SLOW_MEMORY`] from the end of that close, whatever the host answered
//! then and however fast it answers after. Such sandboxes hold at most [`SLOW_CLOSERS`] workers
//! between them, and one while that many closes in flight are slow already. The sandboxes not
//! known to be slow hold at most [`NEW_CLOSERS`], so neither kind shuts the other out. Within
//! [`SLOW_MEMORY`] of its last slow close a sandbox does not hold a worker of the other kind.
//!
//! A window still due after a close is closed again no sooner than a sweep interval after that
//! close ended, however often it is looked at. The window that has waited longest goes first,
//! counted from when it was first found due or from when its retry fell due, so a sandbox that
//! is never confirmed takes its turn behind the ones waiting before it, and windows that keep
//! running out do not keep a retry waiting. A close that ends starts the next one waiting, so
//! a worker is not left idle until the next interval.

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
/// The most of them held by sandboxes whose host is known to answer slowly or not at all.
const SLOW_CLOSERS: usize = 2;
/// The most of them held by sandboxes not known to be slow: the rest is kept for the known.
const NEW_CLOSERS: usize = CLOSERS - 1;
/// How long a close holds its worker before its sandbox counts as slow.
const SLOW_AFTER: Duration = SWEEP_INTERVAL;
/// How long a sandbox stays known to be slow after a close that was. A sandbox can hold a
/// worker of the other kind once in this long, so it is long beside the wait of a control call.
const SLOW_MEMORY: Duration = Duration::from_hours(1);
/// How often the deny after a restart is looked at while the service waits for it.
const SETTLE_POLL: Duration = Duration::from_millis(20);

type Opener = dyn Fn() -> Option<Box<dyn SandboxFacade>> + Send + Sync;

#[derive(Default)]
struct Closing {
    /// The closes in flight: whether each sandbox was known to be slow, and when it started.
    busy: HashMap<InstanceId, (bool, Instant)>,
    /// The windows the host did not confirm closed; each was reported once.
    unconfirmed: HashSet<InstanceId>,
    /// The due windows, and since when each may be closed: since it was first found due, or
    /// a sweep interval after the end of a close that left it due.
    waiting: HashMap<InstanceId, Instant>,
    /// The sandboxes known to be slow, and when the last close that held its worker longer
    /// than [`SLOW_AFTER`] ended. Kept for [`SLOW_MEMORY`], whether or not a window is due.
    slow: HashMap<InstanceId, Instant>,
}

impl Closing {
    /// The closes in flight of sandboxes known to be slow when they started, or of the others.
    fn in_flight(&self, known: bool) -> usize {
        let of_kind = self.busy.values().filter(|(slow, _)| *slow == known);
        of_kind.count()
    }

    /// The closes in flight that are slow at `now`: those of sandboxes known to be slow, and
    /// those that have by now proved slow themselves.
    fn slow_in_flight(&self, now: Instant) -> usize {
        self.busy
            .values()
            .filter(|(slow, started)| *slow || now.saturating_duration_since(*started) > SLOW_AFTER)
            .count()
    }

    /// Whether a close of a sandbox of this kind may start at `now`.
    ///
    /// One worker is the known slow sandboxes' whatever else is in flight, and they take a
    /// second only while that leaves fewer than [`SLOW_CLOSERS`] slow closes in flight.
    fn admits(&self, known: bool, now: Instant) -> bool {
        if known {
            self.in_flight(true) == 0 || self.slow_in_flight(now) < SLOW_CLOSERS
        } else {
            self.in_flight(false) < NEW_CLOSERS
        }
    }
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

    /// Starts a close for each window due by `now` that has none in flight, as far as the
    /// workers go. It does not wait for them: [`Sweep::spawn`] calls it once an interval.
    ///
    /// A window still due after a close is left alone until a sweep interval after that close
    /// ended, so calling this more often asks no host more often.
    pub fn pass(&self, now: Instant) {
        let mut closing = self.lock();
        // Read under the lock, at an instant no earlier than the lock was taken: a close that
        // has recorded its end made its window due before it did, so every record found here
        // is of a window found due here, and none is dropped for a window that is.
        let now = now.max(Instant::now());
        let due = WINDOWS.expired(now);
        closing.unconfirmed.retain(|id| due.contains(id));
        closing.waiting.retain(|id, _| due.contains(id));
        closing
            .slow
            .retain(|_, ended| now.saturating_duration_since(*ended) < SLOW_MEMORY);
        let Closing { busy, waiting, .. } = &mut *closing;
        let mut waiting = due
            .into_iter()
            .map(|id| (*waiting.entry(id.clone()).or_insert(now), id))
            .filter(|(_, id)| !busy.contains_key(id))
            .filter(|(since, _)| *since <= now)
            .collect::<Vec<_>>();
        // The longest waiting first.
        waiting.sort_by_key(|(since, _)| *since);
        for (_, instance_id) in waiting {
            if closing.busy.len() >= CLOSERS {
                break;
            }
            let known = closing.slow.contains_key(&instance_id);
            if !closing.admits(known, now) {
                continue;
            }
            closing.busy.insert(instance_id.clone(), (known, now));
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
        let mut asked = None;
        let confirmed = (self.open)().and_then(|mut facade| {
            // Timed from the lease: a pool that was slow to lend says nothing of the host.
            let began = Instant::now();
            let confirmed = close_due(&mut *facade, instance_id);
            asked = confirmed.map(|_| began.elapsed());
            confirmed
        });
        self.record(instance_id, confirmed, asked);
        // The worker is free now, so the next window waiting for one does not wait for the
        // next interval. A window is still closed no more often than its own interval allows.
        self.pass(Instant::now());
    }

    /// Records the end of one close: `asked` is how long the host took when it was asked.
    fn record(&self, instance_id: &InstanceId, confirmed: Option<bool>, asked: Option<Duration>) {
        let mut closing = self.lock();
        closing.busy.remove(instance_id);
        let ended = Instant::now();
        // Whatever the host answered: one that confirms late held its worker as long as one
        // that failed late, and a fast answer later does not undo it.
        if asked.is_some_and(|took| took > SLOW_AFTER) {
            closing.slow.insert(instance_id.clone(), ended);
        }
        if confirmed == Some(true) {
            closing.unconfirmed.remove(instance_id);
            closing.waiting.remove(instance_id);
            return;
        }
        // Not confirmed, or not asked: the next close of it waits its interval from here, so
        // one that held its worker for longer than the interval is not due again at once.
        closing
            .waiting
            .insert(instance_id.clone(), ended + SWEEP_INTERVAL);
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
