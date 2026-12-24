//! Host-level elastic CPU burst policy for KVM sandboxes.
//!
//! Configured by `SOMA_CPU_BURST` (default: `elastic`):
//! - `elastic` (or `on`, `true`, `1`, unset): proportional `cpu.weight` with host-aware `cpu.max`
//!   burst ceiling up to the Generation's booted vCPUs.
//! - `strict` (or `off`, `false`, `0`): hard `cpu.max` equal to the requested vCPU count.
//! - `cap:<N>`: burst up to at most `N` vCPUs, bounded by booted vCPUs and host headroom.
//! - `ratio:<M>`: burst up to at most `max(allocated * M, M)` vCPUs, bounded by booted vCPUs and
//!   host headroom.
//!
//! Sandboxes launched with `cpu_tier == "dedicated"` always enforce [`CpuBurstMode::Strict`]
//! regardless of `SOMA_CPU_BURST`. Sandboxes launched with `cpu_tier == "eco"` keep the host's
//! elastic burst mode while pinning cgroup `cpu.weight` to [`soma_jail::CPU_WEIGHT_ECO`] (`50`)
//! so idle-burst eco VMs physically yield host CPU to `shared` (`100 * vcpus`) and `dedicated`
//! VMs under contention.

use std::sync::OnceLock;

use soma::CpuTier;
use soma_jail::{CPU_WEIGHT_ECO, CpuBurstMode, CpuSharePlan};

/// Environment variable selecting the host's CPU burst policy.
const ENV_VAR: &str = "SOMA_CPU_BURST";

/// Returns the active host CPU burst mode, cached for the lifetime of this process.
fn mode() -> CpuBurstMode {
    static MODE: OnceLock<CpuBurstMode> = OnceLock::new();
    *MODE.get_or_init(|| match std::env::var(ENV_VAR) {
        Ok(raw) => CpuBurstMode::parse(&raw).unwrap_or_else(|| {
            eprintln!("soma: ignoring unrecognized {ENV_VAR}={raw:?}; defaulting to elastic");
            CpuBurstMode::Elastic
        }),
        Err(_) => CpuBurstMode::Elastic,
    })
}

/// Available logical hardware threads on this host.
fn host_cpus() -> u16 {
    static CPUS: OnceLock<u16> = OnceLock::new();
    *CPUS.get_or_init(|| {
        std::thread::available_parallelism()
            .map_or(1, |count| u16::try_from(count.get()).unwrap_or(u16::MAX))
    })
}

/// Computes the cgroup v2 CPU limits for a sandbox with `allocated_vcpus` on a `booted_vcpus` VM.
#[must_use]
pub(in crate::backend::kvm) fn plan(
    allocated_vcpus: u16,
    booted_vcpus: u16,
    cpu_tier: CpuTier,
) -> CpuSharePlan {
    plan_with_mode(mode(), allocated_vcpus, booted_vcpus, host_cpus(), cpu_tier)
}

/// Computes a [`CpuSharePlan`] for explicit policy inputs (used by tests as well as [`plan`]).
#[must_use]
pub(super) fn plan_with_mode(
    host_mode: CpuBurstMode,
    allocated_vcpus: u16,
    booted_vcpus: u16,
    host_cpus: u16,
    cpu_tier: CpuTier,
) -> CpuSharePlan {
    let effective = match cpu_tier {
        CpuTier::Dedicated => CpuBurstMode::Strict,
        CpuTier::Shared | CpuTier::Eco => host_mode,
    };
    let share = effective.plan(allocated_vcpus, booted_vcpus, host_cpus);
    match cpu_tier {
        CpuTier::Eco => share.with_cpu_weight(CPU_WEIGHT_ECO),
        CpuTier::Shared | CpuTier::Dedicated => share,
    }
}
