//! Deficit scanning, slot reservation, admission, and failure backoff for sterile refill.

use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

use super::{ClaimOutcome, Missing, PoolStatus};
use crate::backend::kvm::host::sterile::{
    PrimedKey, SterileHost, locked,
    pace::Pace,
    parked, pool,
    spawn::{SpawnFailure, retire},
};

/// Checks whether any work is ready or backing off without mutating in-flight counters.
pub(in super::super) fn peek_status(now: Instant) -> PoolStatus {
    let mut desired = locked(&pool().desired);
    let available = parked(&mut desired);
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
        match target.pace.waits_until(now) {
            Some(at) => soonest(at),
            None => return PoolStatus::Ready,
        }
    }
    let spares = available
        .iter()
        .filter(|host| host.primed.is_none())
        .count()
        .saturating_add(desired.spare_in_flight);
    if spares < desired.generic {
        match desired.spare_pace.waits_until(now) {
            Some(at) => soonest(at),
            None => return PoolStatus::Ready,
        }
    }
    wait.map_or(PoolStatus::Done, PoolStatus::Wait)
}

/// Counts ready-to-build slots across all non-backing-off targets and unprimed spares.
pub(super) fn ready_deficit(now: Instant) -> usize {
    let mut desired = locked(&pool().desired);
    let available = parked(&mut desired);
    let mut deficit = 0_usize;
    for target in &desired.targets {
        if target.pace.waits_until(now).is_some() {
            continue;
        }
        let have = available
            .iter()
            .filter(|host| host.primed.as_ref() == Some(&target.key))
            .count()
            .saturating_add(target.in_flight);
        deficit = deficit.saturating_add(target.count.saturating_sub(have));
    }
    if desired.spare_pace.waits_until(now).is_none() {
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
    let available = parked(&mut desired);
    let mut any_probing = false;
    for target in &mut desired.targets {
        let ready = available
            .iter()
            .filter(|host| host.primed.as_ref() == Some(&target.key))
            .count();
        if ready.saturating_add(target.in_flight) >= target.count {
            continue;
        }
        if target.pace.waits_until(now).is_some() {
            continue;
        }
        let probe_only = !target.ever_succeeded || target.pace.is_failing(now);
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
        if desired.spare_pace.waits_until(now).is_some() {
            // Backing off; wait in the outer refill loop.
        } else if desired.spare_pace.is_failing(now) && desired.spare_in_flight > 0 {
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
        let mut desired = locked(&pool().desired);
        let mut available = parked(&mut desired);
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
///
/// The reason of a failure that still holds the shape back stays, even when it is the death of
/// another machine during a build that succeeded.
pub(super) fn note_built(key: Option<&PrimedKey>, failure: Option<SpawnFailure>) {
    let now = Instant::now();
    let settle = |pace: &mut Pace| match failure {
        Some(_) => pace.failed(now),
        None => pace.built(now),
    };
    let mut desired = locked(&pool().desired);
    if let Some(key) = key {
        if let Some(target) = desired.targets.iter_mut().find(|t| &t.key == key) {
            target.in_flight = target.in_flight.saturating_sub(1);
            if failure.is_none() {
                target.ever_succeeded = true;
            }
            settle(&mut target.pace);
            if failure.is_some() || target.pace.waits_until(now).is_none() {
                target.last_failure = failure.map(|failure| failure.reason);
            }
        }
    } else {
        desired.spare_in_flight = desired.spare_in_flight.saturating_sub(1);
        settle(&mut desired.spare_pace);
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
