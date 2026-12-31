//! Checking a desired set: shape, store lookup, slot cap, and the primed memory budget.

use std::path::Path;

use crate::prewarm::{MAX_TARGET_COUNT, MAX_TARGETS, PrewarmError, PrewarmTarget};

use crate::backend::kvm::{host, prepared};

/// Budget for the memory the desired set may commit, in MiB.
const BUDGET: &str = "SOMA_PREWARM_BUDGET_MIB";
/// Per-VM memory charge for idle primed sterile workers, in MiB.
///
/// Primed sterile `soma-vmm` processes map guest RAM lazily and share immutable artifacts; live
/// `smaps_rollup` measurements show ~219 KiB PSS (~1.85 MiB RSS) per primed VM. Charging the full
/// virtual boot RAM (e.g., 2048 MiB) falsely clamps 192-256 GiB hosts to ~32-57 primed VMs even
/// with >170 GiB free RAM. Operators can override this with `SOMA_PREWARM_PER_VM_MIB` (minimum
/// 1 MiB, capped at each Generation's boot memory).
const PER_VM: &str = "SOMA_PREWARM_PER_VM_MIB";
/// Hard cap on total primed slots across all targets on one host.
const MAX_SLOTS: &str = "SOMA_PREWARM_MAX_SLOTS";
/// Share of host memory the budget defaults to, in percent.
const DEFAULT_BUDGET_PERCENT: u64 = 60;
/// Default per-VM idle footprint charged against the prewarm budget, in MiB.
pub(super) const DEFAULT_PER_VM_MIB: u64 = 64;
/// Default aggregate primed-slot ceiling across all targets on one host.
pub(super) const DEFAULT_MAX_SLOTS: usize = 1024;

/// Checks a set and resolves every reference to the prepared Generation it names.
pub(super) fn resolve(targets: &[PrewarmTarget]) -> Result<Vec<host::TargetPlan>, PrewarmError> {
    resolve_in(prepared::store_root().as_deref(), targets)
}

pub(super) fn resolve_in(
    root: Option<&Path>,
    targets: &[PrewarmTarget],
) -> Result<Vec<host::TargetPlan>, PrewarmError> {
    resolve_in_with_max_slots(root, targets, max_slots())
}

pub(super) fn resolve_in_with_max_slots(
    root: Option<&Path>,
    targets: &[PrewarmTarget],
    max_total_slots: usize,
) -> Result<Vec<host::TargetPlan>, PrewarmError> {
    if targets.len() > MAX_TARGETS {
        return Err(PrewarmError::InvalidTarget(format!(
            "at most {MAX_TARGETS} targets"
        )));
    }
    // Every shape problem is named before any reference is looked up, so a malformed set is
    // refused for what is wrong with it and not for the first reference that happens to be absent.
    let mut seen = std::collections::BTreeSet::new();
    let mut total_slots = 0_usize;
    for target in targets {
        let reference = target.reference.trim();
        if reference.is_empty() {
            return Err(PrewarmError::InvalidTarget(
                "a reference is empty".to_owned(),
            ));
        }
        if target.count > MAX_TARGET_COUNT {
            return Err(PrewarmError::InvalidTarget(format!(
                "{reference}: count is at most {MAX_TARGET_COUNT}"
            )));
        }
        if !seen.insert(reference.to_owned()) {
            return Err(PrewarmError::InvalidTarget(format!(
                "{reference} appears twice"
            )));
        }
        total_slots = total_slots.saturating_add(target.count);
    }
    if total_slots > max_total_slots {
        return Err(PrewarmError::InvalidTarget(format!(
            "total count {total_slots} exceeds max_slots {max_total_slots}"
        )));
    }
    let root = root.ok_or(PrewarmError::Unsupported)?;
    let mut plans = Vec::with_capacity(targets.len());
    for target in targets {
        let reference = target.reference.trim();
        let found = prepared::find(Some(root), reference)
            .map_err(|error| store_error(&error, reference))?;
        let memory_mib = found.manifest.shape.memory_bytes / (1024 * 1024);
        if let Some(asked) = target.memory_mib
            && asked != memory_mib
        {
            return Err(PrewarmError::InvalidTarget(format!(
                "{reference}: boot memory is {memory_mib} MiB, not {asked}"
            )));
        }
        plans.push(host::TargetPlan {
            plan: host::PrewarmPlan::new(found, memory_mib),
            count: target.count,
        });
    }
    Ok(plans)
}

pub(super) fn committed_mib(plans: &[host::TargetPlan]) -> Result<u64, PrewarmError> {
    let asks = plans
        .iter()
        .map(|target| (target.count, target.plan.memory_mib()))
        .collect::<Vec<_>>();
    check_budget(&asks, budget_mib(), per_vm_mib())
}

/// Memory charged to the prewarm budget for one idle primed VM of `boot_memory_mib`.
///
/// Charges at most `per_vm_mib` (never below 1 MiB) and never more than the VM's boot memory.
pub(super) const fn primed_vm_mib(boot_memory_mib: u64, per_vm_mib: u64) -> u64 {
    let charge = if per_vm_mib == 0 { 1 } else { per_vm_mib };
    if boot_memory_mib == 0 || charge < boot_memory_mib {
        charge
    } else {
        boot_memory_mib
    }
}

/// The memory a set commits against `budget_mib`, or the refusal when it exceeds it.
pub(super) fn check_budget(
    asks: &[(usize, u64)],
    budget_mib: u64,
    per_vm_mib: u64,
) -> Result<u64, PrewarmError> {
    let requested_mib = asks.iter().fold(0_u64, |total, (count, memory_mib)| {
        let charge = primed_vm_mib(*memory_mib, per_vm_mib);
        total.saturating_add(
            u64::try_from(*count)
                .unwrap_or(u64::MAX)
                .saturating_mul(charge),
        )
    });
    if requested_mib > budget_mib {
        return Err(PrewarmError::BudgetExceeded {
            budget_mib,
            requested_mib,
        });
    }
    Ok(requested_mib)
}

/// The most memory the desired set may commit.
pub(super) fn budget_mib() -> u64 {
    budget_for_host(host_memory_mib(), std::env::var(BUDGET).ok().as_deref())
}

pub(super) fn budget_for_host(host_total_mib: Option<u64>, explicit: Option<&str>) -> u64 {
    if let Some(explicit) = explicit.and_then(|value| value.trim().parse::<u64>().ok()) {
        return explicit;
    }
    host_total_mib.map_or(0, |total| total * DEFAULT_BUDGET_PERCENT / 100)
}

/// Configured idle footprint charged per primed VM, in MiB.
pub(super) fn per_vm_mib() -> u64 {
    parse_per_vm_mib(std::env::var(PER_VM).ok().as_deref())
}

pub(super) fn parse_per_vm_mib(raw: Option<&str>) -> u64 {
    raw.and_then(|value| value.trim().parse::<u64>().ok())
        .map_or(DEFAULT_PER_VM_MIB, |mib| mib.max(1))
}

/// Configured aggregate primed-slot cap across all targets.
pub(super) fn max_slots() -> usize {
    parse_max_slots(std::env::var(MAX_SLOTS).ok().as_deref())
}

pub(super) fn parse_max_slots(raw: Option<&str>) -> usize {
    let hard_max = MAX_TARGETS.saturating_mul(MAX_TARGET_COUNT);
    raw.and_then(|value| value.trim().parse::<usize>().ok())
        .map_or(DEFAULT_MAX_SLOTS, |slots| slots.min(hard_max))
}

fn host_memory_mib() -> Option<u64> {
    let text = std::fs::read_to_string("/proc/meminfo").ok()?;
    let line = text.lines().find(|line| line.starts_with("MemTotal:"))?;
    let kib = line.split_whitespace().nth(1)?.parse::<u64>().ok()?;
    Some(kib / 1024)
}

/// What a failed lookup means to the caller: an absent Generation is the caller's to correct,
/// while a store that cannot be read, a link, an ambiguous or a damaged entry is the host's.
fn store_error(error: &prepared::PreparedError, reference: &str) -> PrewarmError {
    use prepared::PreparedError as E;
    match error {
        E::NotPrepared | E::Uncertified => PrewarmError::UnknownReference(reference.to_owned()),
        E::StoreUnset => PrewarmError::Unsupported,
        E::StoreUnreadable => {
            PrewarmError::StoreUnavailable("the prepared store cannot be read".to_owned())
        }
        E::Linked => PrewarmError::StoreUnavailable(format!(
            "the prepared entry for {reference} is a symbolic link"
        )),
        E::Ambiguous => PrewarmError::StoreUnavailable(format!(
            "more than one prepared entry claims {reference}"
        )),
        E::Damaged => {
            PrewarmError::StoreUnavailable(format!("the prepared entry for {reference} is damaged"))
        }
    }
}

#[cfg(test)]
#[path = "resolve_tests.rs"]
mod tests;
