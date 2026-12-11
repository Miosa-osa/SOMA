//! Deficit scanning, slot reservation, admission, and failure backoff for sterile refill.

use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

use super::{ClaimOutcome, Missing, PoolStatus};
use crate::backend::kvm::host::sterile::{
    PrimedKey, SterileHost, locked, pool,
    spawn::{SpawnFailure, retire},
};

/// The first retry of a shape that failed to build; each further failure doubles it.
const FIRST_RETRY: Duration = Duration::from_secs(5);
/// The longest a failing shape waits between attempts.
const LONGEST_RETRY: Duration = Duration::from_secs(60);

/// Checks whether any work is ready or backing off without mutating in-flight counters.
pub(super) fn peek_status(now: Instant) -> PoolStatus {
    let desired = locked(&pool().desired);
    let available = locked(&pool().available);
    let mut wait: Option<Duration> = None;
    let mut soonest = |until: Instant| {
        let left = until.saturating_duration_since(now);
        wait = Some(wait.map_or(left, |current| current.min(left)));
    };
    for target in &desired.targets {
        let have = available
            .iter()
            .filter(|host| host.primed.as_ref() == Some(&target.key))
            .count()
            .saturating_add(target.in_flight);
        if have >= target.count {
            continue;
        }
        match target.retry_at {
            Some(at) if at > now => soonest(at),
            _ => return PoolStatus::Ready,
        }
    }
    let spares = available
        .iter()
        .filter(|host| host.primed.is_none())
        .count()
        .saturating_add(desired.spare_in_flight);
    if spares < desired.generic {
        match desired.spare_retry_at {
            Some(at) if at > now => soonest(at),
            _ => return PoolStatus::Ready,
        }
    }
    wait.map_or(PoolStatus::Done, PoolStatus::Wait)
}

/// Counts ready-to-build slots across all non-backing-off targets and unprimed spares.
pub(super) fn ready_deficit(now: Instant) -> usize {
    let desired = locked(&pool().desired);
    let available = locked(&pool().available);
    let mut deficit = 0_usize;
    for target in &desired.targets {
        if target.retry_at.is_some_and(|at| at > now) {
            continue;
        }
        let have = available
            .iter()
            .filter(|host| host.primed.as_ref() == Some(&target.key))
            .count()
            .saturating_add(target.in_flight);
        deficit = deficit.saturating_add(target.count.saturating_sub(have));
    }
    if desired.spare_retry_at.is_none_or(|at| at <= now) {
        let spares = available
            .iter()
            .filter(|host| host.primed.is_none())
            .count()
            .saturating_add(desired.spare_in_flight);
        deficit = deficit.saturating_add(desired.generic.saturating_sub(spares));
    }
    deficit
}

/// Claims the next machine to build, reserving its `in_flight` slot under the pool locks.
pub(super) fn claim_next_build(now: Instant, cancel: &AtomicBool) -> ClaimOutcome {
    if cancel.load(Ordering::Acquire) {
        return ClaimOutcome::Done;
    }
    let mut desired = locked(&pool().desired);
    let available = locked(&pool().available);
    let mut any_probing = false;
    for target in &mut desired.targets {
        let ready = available
            .iter()
            .filter(|host| host.primed.as_ref() == Some(&target.key))
            .count();
        if ready.saturating_add(target.in_flight) >= target.count {
            continue;
        }
        if target.retry_at.is_some_and(|at| at > now) {
            continue;
        }
        let probe_only = !target.ever_succeeded || target.failures > 0;
        if probe_only && target.in_flight > 0 {
            any_probing = true;
            continue;
        }
        target.in_flight = target.in_flight.saturating_add(1);
        return ClaimOutcome::Build(Missing::Primed(
            target.build.clone(),
            Box::new(target.key.clone()),
        ));
    }
    let spares = available
        .iter()
        .filter(|host| host.primed.is_none())
        .count();
    if spares.saturating_add(desired.spare_in_flight) < desired.generic {
        if desired.spare_retry_at.is_some_and(|at| at > now) {
            // Backing off; wait in the outer refill loop.
        } else if desired.spare_failures > 0 && desired.spare_in_flight > 0 {
            any_probing = true;
        } else {
            desired.spare_in_flight = desired.spare_in_flight.saturating_add(1);
            return ClaimOutcome::Build(Missing::Spare);
        }
    }
    if any_probing {
        ClaimOutcome::WaitProbe
    } else {
        ClaimOutcome::Done
    }
}

/// Puts a built machine into the pool if the set still wants it; otherwise ends it.
pub(in super::super) fn admit(host: SterileHost, key: Option<&PrimedKey>) -> bool {
    let rejected = {
        let desired = locked(&pool().desired);
        let mut available = locked(&pool().available);
        let wanted = match key {
            Some(key) => desired
                .targets
                .iter()
                .find(|t| &t.key == key)
                .is_some_and(|t| {
                    available
                        .iter()
                        .filter(|held| held.primed.as_ref() == Some(key))
                        .count()
                        < t.count
                }),
            None => {
                available
                    .iter()
                    .filter(|held| held.primed.is_none())
                    .count()
                    < desired.generic
            }
        };
        if wanted {
            available.push(host);
            None
        } else {
            Some(host)
        }
    };
    match rejected {
        None => true,
        Some(host) => {
            retire(host);
            false
        }
    }
}

/// Records the outcome of one build, releases its `in_flight` slot, and wakes waiting workers.
pub(super) fn note_built(key: Option<&PrimedKey>, failure: Option<SpawnFailure>) {
    let now = Instant::now();
    let reason = failure.map(|failure| failure.reason);
    let settle = |failures: &mut u32, retry_at: &mut Option<Instant>| {
        if reason.is_some() {
            *failures = failures.saturating_add(1);
            *retry_at = Some(now + backoff(*failures));
        } else {
            *failures = 0;
            *retry_at = None;
        }
    };
    let mut desired = locked(&pool().desired);
    if let Some(key) = key {
        if let Some(target) = desired.targets.iter_mut().find(|t| &t.key == key) {
            target.in_flight = target.in_flight.saturating_sub(1);
            if reason.is_none() {
                target.ever_succeeded = true;
            }
            settle(&mut target.failures, &mut target.retry_at);
            target.last_failure = reason;
        }
    } else {
        desired.spare_in_flight = desired.spare_in_flight.saturating_sub(1);
        let desired = &mut *desired;
        settle(&mut desired.spare_failures, &mut desired.spare_retry_at);
    }
    pool().wake.notify_all();
}

/// Releases an `in_flight` slot if a build unwinds unexpectedly.
pub(super) fn release_in_flight(key: Option<&PrimedKey>) {
    let mut desired = locked(&pool().desired);
    if let Some(key) = key {
        if let Some(target) = desired.targets.iter_mut().find(|t| &t.key == key) {
            target.in_flight = target.in_flight.saturating_sub(1);
        }
    } else {
        desired.spare_in_flight = desired.spare_in_flight.saturating_sub(1);
    }
    pool().wake.notify_all();
}

fn backoff(failures: u32) -> Duration {
    let doublings = failures.saturating_sub(1).min(6);
    FIRST_RETRY
        .saturating_mul(1 << doublings)
        .min(LONGEST_RETRY)
}
