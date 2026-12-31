//! The prewarm targets a caller sets at runtime: validation, budget, persistence, readback.
//!
//! The pool itself lives in `host::sterile`; this module decides what a desired set is allowed
//! to be, keeps it across restarts, and reports it (ADR 0052).

mod persist;
mod resolve;
mod revision;
#[cfg(test)]
mod tests;

use std::{
    path::Path,
    sync::{Mutex, OnceLock},
};

use soma::BackendFailureKind;

use crate::prewarm::{
    PrewarmError, PrewarmStatus, PrewarmTarget, Source, TargetStatus, UncoveredDemand,
};

use super::host;
use persist::Store;
use resolve::{budget_mib, committed_mib, resolve};

struct Manager {
    store: Option<Store>,
    default_workers: usize,
    source: Source,
    persisted_error: Option<String>,
    committed_mib: u64,
}

fn manager() -> &'static Mutex<Manager> {
    static MANAGER: OnceLock<Mutex<Manager>> = OnceLock::new();
    MANAGER.get_or_init(|| {
        Mutex::new(Manager {
            store: None,
            default_workers: 0,
            source: Source::EnvDefault,
            persisted_error: None,
            committed_mib: 0,
        })
    })
}

/// How many unprimed spare machine hosts to keep alongside the primed targets.
///
/// Clearing all primed targets restores the full configured worker pool, and partial or failing
/// primed sets still keep remaining spare capacity rather than zeroing unprimed workers.
fn unprimed_spares(default_workers: usize, plans: &[host::TargetPlan]) -> usize {
    let primed = plans
        .iter()
        .fold(0_usize, |acc, target| acc.saturating_add(target.count));
    default_workers.saturating_sub(primed)
}

/// Applies the desired set at start, once the scratch disks and heads of lost machines are gone.
///
/// A persisted set wins over the environment. It is built in the background after start with
/// bounded parallel refill workers, so launches in the first moments can miss until the refill
/// catches up (the readback shows the progress); only the environment's single shape is prepared
/// before the service accepts traffic, exactly as it was before targets existed. With no persisted
/// set, or one that cannot be applied, the environment applies, and a persisted set that could not
/// be applied is reported instead of being half-applied.
pub(crate) fn start(state_root: &Path, workers: usize) -> Result<(), BackendFailureKind> {
    // Before this service launches anything, so no launch of it is making a disk meanwhile.
    super::scratch_volume::sweep(crate::backend::machine_host_directory(state_root));
    super::prepared::remove_left_heads(&super::boot::head_root());
    let mut guard = lock();
    let store = Store::new(state_root, super::boot::head::named_head_root().as_deref());
    let loaded = store.load();
    guard.store = Some(store);
    guard.default_workers = workers;
    match loaded {
        Ok(Some(set)) => match resolve(&set).and_then(|plans| {
            let committed = committed_mib(&plans)?;
            Ok((plans, committed))
        }) {
            Ok((plans, committed)) => {
                if check_jail_policy(&plans).is_err() {
                    guard.persisted_error = Some(
                        "jail isolation is configured but its anchors are unusable".to_owned(),
                    );
                } else {
                    let spares = unprimed_spares(workers, &plans);
                    host::install_sets(plans, spares);
                    guard.source = Source::Persisted;
                    guard.committed_mib = committed;
                    return Ok(());
                }
            }
            Err(error) => guard.persisted_error = Some(describe(&error)),
        },
        Ok(None) => {}
        Err(reason) => guard.persisted_error = Some(reason),
    }
    drop(guard);
    super::prewarm_machine_hosts(workers)
}

/// Replaces the desired set, applying it whole or not at all.
///
/// With `if_revision` the set is replaced only while that is still its revision; the comparison
/// and the replacement happen under one lock, so no other writer fits between them.
pub(crate) fn set(
    targets: &[PrewarmTarget],
    if_revision: Option<&str>,
) -> Result<PrewarmStatus, PrewarmError> {
    let plans = resolve(targets)?;
    let committed = committed_mib(&plans)?;
    // On a jailed host, verify the jail anchors are usable before persisting or disturbing the
    // pool; valid jailed hosts route primed targets to attested jailed prewarm workers.
    check_jail_policy(&plans)?;
    let mut guard = lock();
    let Some(store) = &guard.store else {
        return Err(PrewarmError::Unsupported);
    };
    revision::require(if_revision, &status_of(&guard).revision)?;
    store.save(targets).map_err(PrewarmError::Unpersisted)?;
    let spares = unprimed_spares(guard.default_workers, &plans);
    host::install_sets(plans, spares);
    guard.source = Source::Persisted;
    guard.persisted_error = None;
    guard.committed_mib = committed;
    Ok(status_of(&guard))
}

pub(crate) fn status() -> PrewarmStatus {
    status_of(&lock())
}

/// The readback, taken while the caller holds the manager so no set lands inside it.
fn status_of(manager: &Manager) -> PrewarmStatus {
    let pool = host::snapshot();
    let targets: Vec<TargetStatus> = pool
        .targets
        .into_iter()
        .map(|target| TargetStatus {
            reference: target.reference,
            generation_id: target.generation_id,
            memory_mib: target.memory_mib,
            target: target.target,
            prepared: target.prepared,
            building: target.building,
            last_failure: target.last_failure,
            claimed_primed: target.claimed_primed,
            claimed_miss: target.claimed_miss,
        })
        .collect();
    PrewarmStatus {
        revision: revision::of(manager.source, pool.generic_target, &targets),
        source: manager.source,
        persisted_error: manager.persisted_error.clone(),
        budget_mib: budget_mib(),
        committed_mib: manager.committed_mib,
        unprimed_target: pool.generic_target,
        unprimed_prepared: pool.generic_prepared,
        targets,
        uncovered_demand: pool
            .uncovered_demand
            .into_iter()
            .map(|demand| UncoveredDemand {
                reference: demand.reference,
                memory_mib: demand.memory_mib,
                boot_memory_mib: demand.boot_memory_mib,
                targetable: demand.memory_mib == demand.boot_memory_mib,
                claimed_primed: demand.claimed_primed,
                claimed_miss: demand.claimed_miss,
            })
            .collect(),
    }
}

/// Verifies that if jail isolation is configured and primed targets are requested, the jail
/// anchors are usable; fails closed rather than building unjailed workers on a misconfigured host.
pub(super) fn check_jail_policy(plans: &[host::TargetPlan]) -> Result<(), PrewarmError> {
    check_jail_policy_for(
        plans.iter().any(|plan| plan.count > 0),
        super::jailed::Anchors::is_configured(),
        || super::jailed::Anchors::configured().is_ok(),
    )
}

pub(super) fn check_jail_policy_for(
    has_primed: bool,
    jail_configured: bool,
    anchors_usable: impl FnOnce() -> bool,
) -> Result<(), PrewarmError> {
    if jail_configured && has_primed && !anchors_usable() {
        return Err(PrewarmError::Unsupported);
    }
    Ok(())
}

fn lock() -> std::sync::MutexGuard<'static, Manager> {
    manager()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn describe(error: &PrewarmError) -> String {
    match error {
        PrewarmError::UnknownReference(reference) => format!("unknown reference {reference}"),
        PrewarmError::InvalidTarget(reason)
        | PrewarmError::Unpersisted(reason)
        | PrewarmError::StoreUnavailable(reason) => reason.clone(),
        PrewarmError::BudgetExceeded {
            budget_mib,
            requested_mib,
        } => format!("{requested_mib} MiB is over the {budget_mib} MiB budget"),
        PrewarmError::RevisionMismatch { current } => format!("the set is at revision {current}"),
        PrewarmError::Unsupported => "this host prepares nothing".to_owned(),
    }
}
