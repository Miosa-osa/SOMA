//! Holding the workload still while the host captures the machine.
//!
//! A capture holds the kernel's random state, so every copy started from one checkpoint wakes
//! with the same one, and a program that ran before that state was replaced would draw the same
//! "random" values in each of them. The host therefore asks for the hold before it reads the
//! machine. The source lets go when the host says so, right after the read. A copy lets go only
//! after its own [`crate::entropy::repair`], in the step that gives it its identity.
//!
//! Nothing the workload does can keep the host waiting: stopping the programs has one small
//! budget, and a hold nobody ends is ended here after [`soma_guest::PROGRAM_HOLD_LIMIT`].

use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use soma_guest::{
    FlushOutcome, HoldOutcome, HoldRequest, PROGRAM_HOLD_LIMIT, PROGRAM_STOP_BUDGET, ProgramHold,
};

use crate::{console, entropy};

mod flush;
mod kernel;
mod tree;

use kernel::Hierarchy;
use tree::{Stopped, Tree};

pub use flush::volume_mounted;

/// How long the last resort may take to read fresh entropy before it tries again later.
const REFRESH_BUDGET: Duration = Duration::from_secs(1);

/// The hierarchy the programs are stopped through; empty on a kernel that has none.
static HIERARCHY: OnceLock<Hierarchy> = OnceLock::new();

static HELD: Mutex<Held> = Mutex::new(Held {
    now: None,
    untold: 0,
});

struct Held {
    /// What is stopped now, and since when.
    now: Option<(Stopped, Instant)>,
    /// The milliseconds of a hold that ended here before its host came back for it. A capture
    /// can outlast the limit, and its host still asks how long the programs stood still.
    untold: u32,
}

impl Held {
    /// Ends the hold, and answers how long it or the one that ended by itself lasted.
    fn end(&mut self, tree: &impl Tree) -> u32 {
        let untold = std::mem::take(&mut self.untold);
        let Some((stopped, since)) = self.now.take() else {
            return untold;
        };
        tree::go(tree, stopped);
        u32::try_from(since.elapsed().as_millis()).unwrap_or(u32::MAX)
    }

    /// Ends the hold without its host, which may still ask for the answer.
    fn end_overdue(&mut self, tree: &impl Tree) -> u32 {
        self.untold = self.end(tree);
        self.untold
    }
}

fn held() -> MutexGuard<'static, Held> {
    HELD.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Opens this agent's own view of the control group hierarchy.
///
/// It is opened once, before any program of the workload runs: the first mount of the hierarchy
/// decides its options, and one opened later could change those a workload chose for itself.
pub fn prepare() {
    match Hierarchy::open() {
        Ok(hierarchy) => {
            let _ = HIERARCHY.set(hierarchy);
        }
        Err(error) => console::report(&format!("programs cannot be held: {error}")),
    }
}

/// Does what the host asked and says what came of it.
pub fn perform(request: HoldRequest) -> HoldOutcome {
    match request {
        HoldRequest::Hold { flush_millis } => {
            // Before the hold, because writing takes as long as the disk needs and the workload
            // should not stand still for it.
            let flush = flush_millis.map_or(FlushOutcome::NotRequested, |millis| {
                flush::before(Instant::now() + Duration::from_millis(u64::from(millis)))
            });
            let programs = hold();
            HoldOutcome::Hold { programs, flush }
        }
        HoldRequest::Release => HoldOutcome::Released {
            held_millis: release(),
        },
    }
}

fn hold() -> ProgramHold {
    // One hold at a time: what a request before this one stopped is let go first, so that its
    // record is not lost.
    release();
    let Some(hierarchy) = HIERARCHY.get() else {
        return ProgramHold::Unsupported;
    };
    let since = Instant::now();
    let Ok((stopped, programs)) = tree::stop(hierarchy, since + PROGRAM_STOP_BUDGET) else {
        return ProgramHold::Unsupported;
    };
    held().now = Some((stopped, since));
    programs
}

/// Lets every program run on, and answers for how many milliseconds they stood still.
///
/// A copy calls this only once its random state is its own.
pub fn release() -> u32 {
    HIERARCHY.get().map_or(0, |hierarchy| held().end(hierarchy))
}

/// Ends a hold whose host never came back for it; called while the agent waits for the host.
///
/// This machine cannot tell whether it is the source or a copy that has not been given an
/// identity yet, so it takes fresh entropy first. Without that it holds on and tries again.
pub fn release_overdue() {
    let Some(hierarchy) = HIERARCHY.get() else {
        return;
    };
    let mut held = held();
    let overdue =
        (held.now.as_ref()).is_some_and(|(_, since)| since.elapsed() >= PROGRAM_HOLD_LIMIT);
    if overdue && entropy::refresh(Instant::now() + REFRESH_BUDGET).is_ok() {
        let millis = held.end_overdue(hierarchy);
        console::report(&format!("released programs held for {millis} ms"));
    }
}
