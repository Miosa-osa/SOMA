//! A host of several sandboxes that every facade of a pool reaches, for the egress sweep's tests.
//!
//! Each sandbox's machine host answers a change of its egress at once, after a while, or not
//! until it is released, and the host keeps every ask with the facade it came through and the
//! instants it began and ended.

use std::{
    collections::{HashMap, HashSet},
    convert::Infallible,
    sync::{
        Arc, Condvar, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use soma::{BackendKind, InstanceId, SandboxEntry, SandboxLiveness, SandboxPhase};
use soma_api::{FacadePool, SandboxFacade, egress::Sweep};
use soma_local::{EgressSetFailure, EgressSetOutcome, EgressSetRequest};

use super::{FakeFacade, Mode};

/// Longer than any test waits for the sweep, so a silent host never answers by itself.
const SILENCE: Duration = Duration::from_secs(40);

/// One ask of the host: the sandbox, the facade that asked, when it arrived, and when it was
/// answered.
pub struct Ask {
    pub instance: InstanceId,
    pub facade: usize,
    pub began: Instant,
    pub ended: Option<Instant>,
}

#[derive(Default)]
pub struct State {
    pub asks: Vec<Ask>,
    /// The sandboxes whose egress the rules permit.
    pub open: HashSet<InstanceId>,
    /// How many of a sandbox's next asks are answered at once that the broker is unavailable.
    pub refusing: HashMap<InstanceId, usize>,
    /// The sandboxes whose machine host answers nothing until it is released.
    pub silent: HashSet<InstanceId>,
    /// The sandboxes whose machine host takes this long and then answers that it failed.
    pub slow: HashMap<InstanceId, Duration>,
    /// The sandboxes whose machine host takes this long and then does what it was asked.
    pub late: HashMap<InstanceId, Duration>,
}

/// A host of several sandboxes, reached by every facade of a pool.
#[derive(Default)]
pub struct Host {
    state: Mutex<State>,
    changed: Condvar,
}

impl Host {
    pub fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Answers one change of one sandbox's egress that came through the facade numbered
    /// `facade`, as that sandbox's machine host does.
    pub fn set(
        &self,
        facade: usize,
        instance: &InstanceId,
        request: EgressSetRequest,
    ) -> Result<EgressSetOutcome, EgressSetFailure> {
        let mut state = self.lock();
        let ask = state.asks.len();
        state.asks.push(Ask {
            instance: instance.clone(),
            facade,
            began: Instant::now(),
            ended: None,
        });
        let refused = state
            .refusing
            .get_mut(instance)
            .filter(|left| **left > 0)
            .map(|left| *left -= 1)
            .is_some();
        let failed = if refused {
            true
        } else if let Some(takes) = state.slow.get(instance).copied() {
            drop(state);
            thread::sleep(takes);
            state = self.lock();
            true
        } else if let Some(takes) = state.late.get(instance).copied() {
            drop(state);
            thread::sleep(takes);
            state = self.lock();
            false
        } else {
            let deadline = Instant::now() + SILENCE;
            while state.silent.contains(instance) && Instant::now() < deadline {
                state = self
                    .changed
                    .wait_timeout(state, Duration::from_millis(50))
                    .unwrap_or_else(PoisonError::into_inner)
                    .0;
            }
            false
        };
        state.asks[ask].ended = Some(Instant::now());
        if failed {
            return Err(EgressSetFailure::Unavailable);
        }
        let changed = if request.open {
            state.open.insert(instance.clone())
        } else {
            state.open.remove(instance)
        };
        Ok(EgressSetOutcome {
            open: request.open,
            dns: request.open && request.dns,
            changed,
        })
    }

    pub fn asks_of(&self, instance: &InstanceId) -> usize {
        let state = self.lock();
        state
            .asks
            .iter()
            .filter(|ask| &ask.instance == instance)
            .count()
    }

    pub fn is_open(&self, instance: &InstanceId) -> bool {
        self.lock().open.contains(instance)
    }

    /// Lets every silent machine host answer.
    pub fn release(&self) {
        self.lock().silent.clear();
        self.changed.notify_all();
    }

    /// The most asks of the host that were unanswered at one instant, among those `counted`.
    pub fn most_at_once(&self, counted: impl Fn(&Ask) -> bool) -> usize {
        let state = self.lock();
        let asks = state.asks.iter().filter(|ask| counted(ask));
        asks.clone()
            .map(|ask| {
                asks.clone()
                    .filter(|other| {
                        other.began <= ask.began
                            && other.ended.is_none_or(|ended| ended > ask.began)
                    })
                    .count()
            })
            .max()
            .unwrap_or(0)
    }
}

/// A pool of `facades` on `host`, whose durable state holds `sandboxes` as a previous process
/// left them, and the sweep as `main` builds it: each close on a lease of its own. The facades
/// are numbered from zero in `egress.facade`, and the host keeps the number with each ask.
pub fn service(
    host: &Arc<Host>,
    facades: usize,
    sandboxes: &[InstanceId],
) -> (FacadePool<FakeFacade>, Sweep) {
    let entries = sandboxes
        .iter()
        .map(|id| {
            SandboxEntry::new(
                id.clone(),
                SandboxPhase::Active,
                BackendKind::LinuxKvm,
                None,
                SandboxLiveness::Live,
            )
        })
        .collect::<Vec<_>>();
    let numbers = AtomicUsize::new(0);
    let pool = FacadePool::open(facades, || {
        let mut facade = FakeFacade::new(Mode::Succeed).holding(entries.clone());
        let number = numbers.fetch_add(1, Ordering::Relaxed);
        let host = Arc::clone(host);
        facade.egress.facade = number;
        facade.egress.host = Some(Arc::new(move |instance, request| {
            host.set(number, instance, request)
        }));
        Ok::<_, Infallible>(facade)
    })
    .unwrap_or_else(|never| match never {});
    let leased = pool.clone();
    let sweep = Sweep::new(move || {
        leased
            .acquire_timeout(Duration::from_secs(1))
            .map(|lease| Box::new(lease) as Box<dyn SandboxFacade>)
    });
    (pool, sweep)
}

/// Runs the sweep as its thread does, a pass at a time, until `done`.
pub fn sweep_until(sweep: &Sweep, what: &str, done: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !done() {
        assert!(
            Instant::now() < deadline,
            "the sweep never got there: {what}"
        );
        sweep.pass(Instant::now());
        thread::sleep(Duration::from_millis(10));
    }
}
