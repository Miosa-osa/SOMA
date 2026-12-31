//! Live resize of the machine this process holds.
//!
//! CPU is a share: the cgroup that holds the machine's threads is told how much CPU time it may
//! use per period, up to the vCPUs the machine booted with. The guest keeps seeing the cores it
//! booted with, and the host stops granting more time than the share, so the number reported is
//! the cap the kernel read back and nothing else.

use std::path::PathBuf;

use soma::InstanceId;
use soma_jail::{CgroupError, CgroupLeaf, CpuSharePlan};

use super::{KvmBackend, held::Held};

pub(in crate::backend::kvm) mod burst;
mod capture;
pub(in crate::backend::kvm) mod ccd;
mod link;
mod memory;
mod size;
use crate::{CpuResize, DimensionState, ResizeFailure, ResizeOutcome, ResizeRequest};
pub(super) use size::Size;

/// Names the delegated cgroup2 subtree live limits are created under for an unjailed host.
pub(super) const CGROUP_ROOT: &str = "SOMA_JAIL_CGROUP_ROOT";

impl KvmBackend {
    /// Applies `request` to the sandbox this process is driving.
    pub(super) fn resize_resident(
        &mut self,
        instance: &InstanceId,
        request: ResizeRequest,
    ) -> Result<ResizeOutcome, ResizeFailure> {
        use ResizeFailure::{NotFound, Unavailable};
        let live = self.addressed(instance, NotFound, Unavailable)?;
        let jailed = matches!(live.held, Held::Jailed(_));
        let host_pid = live.held.host_pid();
        let cpu = match request.cpu_count {
            None => report(
                live.vcpus,
                live.cpu_limit,
                None,
                DimensionState::Unchanged,
                None,
            ),
            Some(wanted) => resize_cpu(instance, live, wanted, jailed),
        };
        let mut link = link::Link::of(&mut live.held, instance);
        let memory = match request.memory_mb {
            None => memory::current(&mut link, live.memory_mib),
            Some(wanted) => memory::resize(
                &mut link,
                live.memory_mib,
                wanted,
                &memory::REAL,
                &mut std::thread::sleep,
            ),
        };
        live.take_given(&memory);
        Ok(ResizeOutcome {
            host_pid,
            cpu,
            memory,
        })
    }
}

impl KvmBackend {
    /// Brings a machine that was just launched to the limits its request named.
    ///
    /// A Generation boots at its own vCPU count and memory. A smaller vCPU request is a CPU
    /// quota and a larger memory request is plugged memory, both applied before the Launch is
    /// answered so the shape it reports is the shape the machine has.
    pub(super) fn fit_to_request(
        &mut self,
        instance: &InstanceId,
        shape: &soma::MachineShape,
    ) -> Result<(), soma::BackendFailureKind> {
        use soma::BackendFailureKind::Unavailable;
        let Some(live) = self.live_for(instance) else {
            return Err(Unavailable);
        };
        let jailed = matches!(live.held, Held::Jailed(_));
        if shape.vcpu_count() != live.cpu_limit {
            let applied = resize_cpu(instance, live, shape.vcpu_count(), jailed);
            if applied.state != DimensionState::AppliedLive {
                return Err(Unavailable);
            }
        } else if !jailed {
            // Unjailed hosts join a fresh leaf with default cpu.weight (100) and unbounded
            // cpu.max; apply the burst plan when a cgroup root is configured so full-size
            // sandboxes carry their proportional cpu.weight under contention.
            apply_initial_unjailed_cpu(instance, live);
        }
        if shape.memory_mib() > live.memory_mib {
            let plugged = memory::resize(
                &mut link::Link::of(&mut live.held, instance),
                live.memory_mib,
                shape.memory_mib(),
                &memory::REAL,
                &mut std::thread::sleep,
            );
            if plugged.state != DimensionState::AppliedLive
                || plugged.total_mb != shape.memory_mib()
            {
                return Err(Unavailable);
            }
        }
        Ok(())
    }
}

/// What a requested vCPU count means for a machine.
#[derive(Debug, Eq, PartialEq)]
enum CpuPlan {
    Reject(&'static str),
    Same,
    Apply,
}

/// Decides, before anything is written, whether `wanted` vCPUs can be given.
fn plan_cpu(booted: u16, current: u16, wanted: u16) -> CpuPlan {
    if wanted == 0 || wanted > booted {
        CpuPlan::Reject("outside_booted_vcpus")
    } else if wanted == current {
        CpuPlan::Same
    } else {
        CpuPlan::Apply
    }
}

fn resize_cpu(
    instance: &InstanceId,
    live: &mut super::lifecycle::Live,
    wanted: u16,
    jailed: bool,
) -> CpuResize {
    let booted = live.vcpus;
    let say =
        |state, reason: &str| report(booted, live.cpu_limit, Some(wanted), state, Some(reason));
    match plan_cpu(booted, live.cpu_limit, wanted) {
        CpuPlan::Reject(reason) => return say(DimensionState::Unsupported, reason),
        CpuPlan::Same => {
            return report(
                booted,
                live.cpu_limit,
                Some(wanted),
                DimensionState::Unchanged,
                None,
            );
        }
        CpuPlan::Apply => {}
    }
    let share = burst::plan(wanted, booted, live.cpu_tier);
    let applied = if let Held::Jailed(jailed) = &live.held
        && let Some(leaf) = jailed.cgroup()
    {
        apply_cpu_share(leaf, share)
    } else {
        let Some(root) = std::env::var_os(CGROUP_ROOT).map(PathBuf::from) else {
            return say(DimensionState::Unsupported, "no_cgroup_root");
        };
        let leaf = match leaf_for(&root, instance, jailed) {
            Ok(leaf) => leaf,
            Err(reason) => return say(DimensionState::Failed, reason),
        };
        apply_cpu_share(&leaf, share)
    };
    if let Err(reason) = applied {
        return say(DimensionState::Failed, reason);
    }
    live.cpu_limit = wanted;
    report(
        booted,
        wanted,
        Some(wanted),
        DimensionState::AppliedLive,
        None,
    )
}

fn apply_initial_unjailed_cpu(instance: &InstanceId, live: &super::lifecycle::Live) {
    let Some(root) = std::env::var_os(CGROUP_ROOT).map(PathBuf::from) else {
        return;
    };
    let Ok(leaf) = leaf_for(&root, instance, false) else {
        return;
    };
    let share = burst::plan(live.cpu_limit, live.vcpus, live.cpu_tier);
    let _ignored = apply_cpu_share(&leaf, share);
    let _ignored = ccd::apply_to_leaf(&leaf, live.vcpus);
}

pub(in crate::backend::kvm) fn apply_cpu_share(
    leaf: &CgroupLeaf,
    share: CpuSharePlan,
) -> Result<(), &'static str> {
    match leaf.set_cpu_weight(share.cpu_weight) {
        Ok(applied) if applied == share.cpu_weight => {}
        // Kernels without CONFIG_FAIR_GROUP_SCHED omit cpu.weight.
        Err(CgroupError::Write {
            errno: libc::ENOENT,
            ..
        }) => {}
        Ok(_) => return Err("kernel_reported_a_different_weight"),
        Err(_) => return Err("cgroup_write_failed"),
    }
    match leaf.set_cpu_max(share.cpu_max) {
        Ok(applied) if applied == share.cpu_max => {}
        Ok(_) => return Err("kernel_reported_a_different_share"),
        Err(_) => return Err("cgroup_write_failed"),
    }
    let burst_us = share.cpu_max_burst_us.min(share.cpu_max.quota_us);
    match leaf.set_cpu_max_burst(burst_us) {
        Ok(Some(applied)) if applied == burst_us => Ok(()),
        Ok(None) => Ok(()),
        Ok(_) => Err("kernel_reported_a_different_burst"),
        Err(_) => Err("cgroup_write_failed"),
    }
}

/// The leaf that holds this machine's threads: the jail's own, or one made for an unjailed host.
fn leaf_for(
    root: &std::path::Path,
    instance: &InstanceId,
    jailed: bool,
) -> Result<CgroupLeaf, &'static str> {
    let name = format!("soma-{}", instance.as_str());
    if jailed {
        return CgroupLeaf::open_existing(root, &name).map_err(|_| "jail_leaf_missing");
    }
    let live_name = format!("{name}-live");
    if let Ok(leaf) = CgroupLeaf::open_existing(root, &live_name)
        && i32::try_from(std::process::id()).is_ok_and(|pid| leaf.contains(pid).unwrap_or(false))
    {
        return Ok(leaf);
    }
    // Sweeping removes empty leaves and a new leaf is empty until the move, so the three happen
    // under the one lock every claimed host uses.
    super::host::under_root_lock(root, || {
        sweep_finished_leaves(root);
        let leaf = CgroupLeaf::create_cpu_only(root, &live_name)
            .map_err(|_| "cpu_controller_not_delegated")?;
        leaf.attach(std::process::id())
            .map_err(|_| "cannot_join_cpu_leaf")?;
        Ok(leaf)
    })
    .unwrap_or(Err("cannot_lock_cpu_subtree"))
}

/// Removes the live-share leaves of machines that have ended.
///
/// A machine host joins its own leaf and exits without being able to remove it, so every sandbox that
/// ever ran with a CPU share would leave an empty directory behind. `remove_dir` on a cgroup succeeds
/// only when nothing runs in it, so this can never take a leaf from a live machine, and every launch
/// that makes a leaf clears the finished ones first.
pub(super) fn sweep_finished_leaves(root: &std::path::Path) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with("soma-") && name.ends_with("-live") {
            let _ignored = std::fs::remove_dir(entry.path());
        }
    }
}

fn report(
    booted: u16,
    applied: u16,
    requested: Option<u16>,
    state: DimensionState,
    reason: Option<&str>,
) -> CpuResize {
    CpuResize {
        state,
        requested,
        applied,
        booted,
        reason: reason.map(ToOwned::to_owned),
    }
}

#[cfg(test)]
mod tests;
