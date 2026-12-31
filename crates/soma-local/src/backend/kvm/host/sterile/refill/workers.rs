//! Bounded parallel worker execution for sterile machine host refill and startup prewarm.

use std::{
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use soma::BackendFailureKind;

use super::{
    ClaimOutcome, MAX_REFILL_CONCURRENCY, Missing,
    schedule::{admit, claim_next_build, note_built, ready_deficit, release_in_flight},
};
use crate::backend::kvm::host::sterile::{
    PrewarmPlan, PrimedKey, SterileHost, locked, parked, pool,
    spawn::{retire, spawn, spawn_explained},
};

/// Ensures an `in_flight` slot is always released even if a build closure panics.
struct InFlightGuard {
    key: Option<PrimedKey>,
    armed: bool,
}

impl InFlightGuard {
    const fn new(key: Option<PrimedKey>) -> Self {
        Self { key, armed: true }
    }

    const fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        if self.armed {
            release_in_flight(self.key.as_ref());
        }
    }
}

/// Runs one bounded parallel refill pass, joining every worker cleanly before returning.
pub(super) fn run_pass(concurrency: usize, cancel: &AtomicBool) -> usize {
    if cancel.load(Ordering::Acquire) {
        return 0;
    }
    let max_workers = concurrency.clamp(1, MAX_REFILL_CONCURRENCY);
    let deficit = ready_deficit(Instant::now());
    if deficit == 0 {
        return 0;
    }
    let worker_count = max_workers.min(deficit);
    if worker_count <= 1 {
        return worker_loop(cancel);
    }
    let kept = AtomicUsize::new(0);
    thread::scope(|scope| {
        for index in 1..worker_count {
            let kept_ref = &kept;
            let _ = thread::Builder::new()
                .name(format!("soma-sterile-w{index}"))
                .spawn_scoped(scope, move || {
                    let built = worker_loop(cancel);
                    kept_ref.fetch_add(built, Ordering::Relaxed);
                });
        }
        let local = worker_loop(cancel);
        kept.fetch_add(local, Ordering::Relaxed);
    });
    kept.load(Ordering::Relaxed)
}

fn worker_loop(cancel: &AtomicBool) -> usize {
    let mut kept = 0;
    loop {
        match claim_next_build(Instant::now(), cancel) {
            ClaimOutcome::Build(missing) => {
                let key = match &missing {
                    Missing::Primed(_, key) => Some(key.as_ref().clone()),
                    Missing::Spare => None,
                };
                let mut guard = InFlightGuard::new(key.clone());
                let built = match &missing {
                    Missing::Primed(build, _) => build(),
                    Missing::Spare => spawn_explained(None),
                };
                guard.disarm();
                match built {
                    Ok(host) => {
                        // Admit before releasing `in_flight` so `ready + in_flight` never dips
                        // below the target count and cannot trigger redundant builds.
                        let admitted = admit(host, key.as_ref());
                        note_built(key.as_ref(), None);
                        if admitted {
                            kept += 1;
                        }
                    }
                    Err(failure) => note_built(key.as_ref(), Some(failure)),
                }
            }
            ClaimOutcome::WaitProbe => {
                if !wait_for_probe_change(cancel) {
                    break;
                }
            }
            ClaimOutcome::Done => break,
        }
    }
    kept
}

/// Waits until an in-flight probe completes, `desired` changes, or `cancel` is set.
fn wait_for_probe_change(cancel: &AtomicBool) -> bool {
    let desired = locked(&pool().desired);
    if cancel.load(Ordering::Acquire) {
        return false;
    }
    let any_in_flight =
        desired.spare_in_flight > 0 || desired.targets.iter().any(|target| target.in_flight > 0);
    if !any_in_flight {
        return true;
    }
    let _ = pool()
        .wake
        .wait_timeout(desired, Duration::from_millis(250));
    !cancel.load(Ordering::Acquire)
}

/// Synchronously builds up to `target` sterile hosts at startup with bounded parallelism.
///
/// Terminates and reaps all hosts created in this call if any spawn fails so startup never
/// leaks half-built worker processes.
pub(super) fn prewarm_parallel(
    target: usize,
    plan: Option<&PrewarmPlan>,
    concurrency: usize,
) -> Result<(), BackendFailureKind> {
    let have = {
        let mut desired = locked(&pool().desired);
        parked(&mut desired).len()
    };
    let needed = target.saturating_sub(have);
    if needed == 0 {
        return Ok(());
    }
    let worker_count = concurrency.clamp(1, MAX_REFILL_CONCURRENCY).min(needed);
    let remaining = AtomicUsize::new(needed);
    let failed = AtomicBool::new(false);
    let first_error: Mutex<Option<BackendFailureKind>> = Mutex::new(None);
    let built: Mutex<Vec<SterileHost>> = Mutex::new(Vec::with_capacity(needed));

    let run = || {
        while !failed.load(Ordering::Acquire) {
            let prev =
                remaining.fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| n.checked_sub(1));
            if prev.is_err() {
                break;
            }
            match spawn(plan) {
                Ok(host) => built
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(host),
                Err(kind) => {
                    failed.store(true, Ordering::Release);
                    let mut slot = first_error
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if slot.is_none() {
                        *slot = Some(kind);
                    }
                    break;
                }
            }
        }
    };

    if worker_count <= 1 {
        run();
    } else {
        thread::scope(|scope| {
            for index in 1..worker_count {
                let _ = thread::Builder::new()
                    .name(format!("soma-prewarm-w{index}"))
                    .spawn_scoped(scope, run);
            }
            run();
        });
    }

    let mut hosts = built
        .into_inner()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(error) = first_error
        .into_inner()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
    {
        for host in hosts {
            retire(host);
        }
        return Err(error);
    }
    if let Some(plan) = plan {
        let key = plan.key();
        let mut desired = locked(&pool().desired);
        if let Some(entry) = desired.targets.iter_mut().find(|t| t.key == key) {
            entry.ever_succeeded = true;
        }
    }
    locked(&pool().available).append(&mut hosts);
    Ok(())
}
