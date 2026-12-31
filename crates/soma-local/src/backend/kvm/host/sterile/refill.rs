//! Bounded parallel background refill for sterile machine hosts.
//!
//! A shape that cannot be built, or whose prepared machine died, records why and backs off, and
//! other shapes keep building without starving. While a shape has not yet succeeded or has
//! unforgotten failures, at most one worker probes it so a broken Generation never triggers a
//! parallel spawn storm; healthy shapes and unprimed spares scale up to the configured worker
//! concurrency. A machine whose build finishes after a shrink is terminated and reaped rather
//! than kept outside the budget.

mod schedule;
mod workers;

use std::{
    sync::atomic::Ordering,
    thread,
    time::{Duration, Instant},
};

use super::{Builder, PrewarmPlan, PrimedKey, locked, parked, pool};
#[cfg(test)]
pub(super) use schedule::admit;
pub(super) use schedule::peek_status;

/// Environment override for bounded parallel sterile refill concurrency.
const REFILL_CONCURRENCY_ENV: &str = "SOMA_STERILE_REFILL_CONCURRENCY";
/// Default number of concurrent workers refilling sterile hosts during bursts.
pub(super) const DEFAULT_REFILL_CONCURRENCY: usize = 4;
/// Upper bound on refill workers to prevent CPU/IO oversubscription.
pub(super) const MAX_REFILL_CONCURRENCY: usize = 16;

/// Refill delay when the pool still has ready headroom, so maintenance does not inflate TTI.
const REFILL_DELAY: Duration = Duration::from_millis(250);
/// How often a refill that is only waiting on a backoff looks at the set again.
const WAIT_SLICE: Duration = Duration::from_secs(1);

/// What the next machine to build is.
pub(super) enum Missing {
    Primed(Builder, Box<PrimedKey>),
    Spare,
}

/// Outcome of claiming one build slot for a refill worker.
pub(super) enum ClaimOutcome {
    Build(Missing),
    /// A shape is running a single-worker probe; wait for it to finish before exiting.
    WaitProbe,
    /// Everything short is backing off or done.
    Done,
}

/// Summary of remaining refill work without claiming a build slot.
pub(super) enum PoolStatus {
    Ready,
    Wait(Duration),
    Done,
}

/// Configured bounded worker concurrency for sterile pool refill.
pub(super) fn configured_concurrency() -> usize {
    parse_concurrency(std::env::var(REFILL_CONCURRENCY_ENV).ok().as_deref())
}

pub(super) fn parse_concurrency(raw: Option<&str>) -> usize {
    raw.and_then(|value| value.trim().parse::<usize>().ok())
        .map_or(DEFAULT_REFILL_CONCURRENCY, |n| {
            n.clamp(1, MAX_REFILL_CONCURRENCY)
        })
}

pub(super) fn schedule_refill() {
    let sterile_pool = pool();
    sterile_pool.shutdown.store(false, Ordering::Release);
    // Wake an already-running refill thread sleeping on REFILL_DELAY or backoff.
    sterile_pool.wake.notify_all();
    if sterile_pool
        .replenishing
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    let started = thread::Builder::new()
        .name("soma-sterile-refill".to_owned())
        .spawn(|| {
            wait_initial_delay();
            loop {
                if pool().shutdown.load(Ordering::Acquire) {
                    pool().replenishing.store(false, Ordering::Release);
                    return;
                }
                workers::run_pass(configured_concurrency(), &pool().shutdown);
                if pool().shutdown.load(Ordering::Acquire) {
                    pool().replenishing.store(false, Ordering::Release);
                    return;
                }
                match peek_status(Instant::now()) {
                    PoolStatus::Wait(wait) => wait_on_wake(wait.min(WAIT_SLICE)),
                    PoolStatus::Ready => {}
                    PoolStatus::Done => {
                        pool().replenishing.store(false, Ordering::Release);
                        // A change that landed between the last look and the flag is not lost.
                        if pool().shutdown.load(Ordering::Acquire)
                            || matches!(peek_status(Instant::now()), PoolStatus::Done)
                        {
                            return;
                        }
                        if pool()
                            .replenishing
                            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                            .is_err()
                        {
                            return;
                        }
                    }
                }
            }
        });
    if started.is_err() {
        sterile_pool.replenishing.store(false, Ordering::Release);
    }
}

/// Signals any background refill thread to exit cleanly without starting new builds.
#[cfg(test)]
pub(super) fn request_shutdown() {
    let sterile_pool = pool();
    sterile_pool.shutdown.store(true, Ordering::Release);
    sterile_pool.wake.notify_all();
}

/// Builds what is missing with bounded parallelism; returns how many machines were kept.
#[cfg(test)]
pub(super) fn refill_pass() -> usize {
    let cancel = std::sync::atomic::AtomicBool::new(false);
    workers::run_pass(configured_concurrency(), &cancel)
}

#[cfg(test)]
pub(super) fn refill_pass_with(
    concurrency: usize,
    cancel: &std::sync::atomic::AtomicBool,
) -> usize {
    workers::run_pass(concurrency, cancel)
}

pub(super) fn prewarm_parallel(
    target: usize,
    plan: Option<&PrewarmPlan>,
) -> Result<(), soma::BackendFailureKind> {
    workers::prewarm_parallel(target, plan, configured_concurrency())
}

/// Waits `REFILL_DELAY` only when the pool still has ready headroom; when depleted under burst,
/// begins refilling immediately.
fn wait_initial_delay() {
    let deadline = Instant::now() + REFILL_DELAY;
    let mut desired = locked(&pool().desired);
    while !pool().shutdown.load(Ordering::Acquire) {
        let depleted = {
            let available = parked(&mut desired);
            let target_depleted = desired.targets.iter().any(|target| {
                target.count > 0
                    && !available
                        .iter()
                        .any(|host| host.primed.as_ref() == Some(&target.key))
            });
            let spare_depleted =
                desired.generic > 0 && !available.iter().any(|host| host.primed.is_none());
            target_depleted || spare_depleted
        };
        if depleted {
            return;
        }
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            return;
        };
        if remaining.is_zero() {
            return;
        }
        let (guard, timeout) = pool()
            .wake
            .wait_timeout(desired, remaining)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        desired = guard;
        if timeout.timed_out() {
            return;
        }
    }
}

fn wait_on_wake(duration: Duration) {
    let desired = locked(&pool().desired);
    if pool().shutdown.load(Ordering::Acquire) {
        return;
    }
    let _ = pool().wake.wait_timeout(desired, duration);
}
