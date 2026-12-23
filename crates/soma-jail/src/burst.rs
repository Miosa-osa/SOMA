//! Elastic CPU burst planning for cgroup v2 leaves.
//!
//! Every sandbox carries a proportional `cpu.weight` derived from its requested vCPU share so
//! multi-tenant contention remains fair under Linux EEVDF/CFS, paired with a `cpu.max` ceiling
//! that either allows host-aware bursting up to the machine's booted vCPU count or enforces a
//! strict quota cap.

use crate::spec::CpuMax;

/// The scheduling period every cgroup CPU quota is expressed against (100 ms).
pub const CPU_PERIOD_US: u64 = 100_000;
/// Minimum `cpu.weight` accepted by Linux cgroup v2.
pub const CPU_WEIGHT_MIN: u32 = 1;
/// Maximum `cpu.weight` accepted by Linux cgroup v2.
pub const CPU_WEIGHT_MAX: u32 = 10_000;
/// Fair-share weight granted per allocated vCPU (matches the Linux cgroup v2 default of 100).
pub const CPU_WEIGHT_PER_VCPU: u32 = 100;
/// Low `cpu.weight` assigned to idle-burst `eco` sandboxes so they yield host CPU under
/// contention to `shared` (`100 * vcpus`) and `dedicated` VMs.
pub const CPU_WEIGHT_ECO: u32 = 50;

/// Computes the proportional Linux cgroup v2 `cpu.weight` for `vcpus`, clamped to `1..=10000`.
#[must_use]
pub fn cpu_weight_for_vcpus(vcpus: u16) -> u32 {
    u32::from(vcpus.max(1))
        .saturating_mul(CPU_WEIGHT_PER_VCPU)
        .clamp(CPU_WEIGHT_MIN, CPU_WEIGHT_MAX)
}

/// How a host converts a sandbox's logical vCPU allocation into cgroup v2 CPU limits.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum CpuBurstMode {
    /// Proportional `cpu.weight` with a host-aware `cpu.max` burst ceiling up to `booted_vcpus`.
    ///
    /// Reserves 25% of host hardware threads for host services and IRQ handling when computing
    /// opportunistic burst headroom, while never capping below the sandbox's allocated vCPUs.
    #[default]
    Elastic,
    /// Hard `cpu.max` equal to the sandbox's allocated vCPU count, plus proportional `cpu.weight`.
    Strict,
    /// Elastic bursting bounded by an explicit maximum of `u16` vCPUs (also subject to host cap).
    Cap(u16),
    /// Elastic bursting bounded by `max(allocated * ratio, ratio)` vCPUs (also subject to host cap).
    Ratio(u16),
}

impl CpuBurstMode {
    /// Parses a mode specification from an operator configuration string such as `SOMA_CPU_BURST`.
    ///
    /// Accepted forms (case-insensitive, surrounding whitespace ignored):
    /// - `""`, `"elastic"`, `"on"`, `"true"`, `"1"` -> [`Self::Elastic`]
    /// - `"strict"`, `"off"`, `"false"`, `"0"` -> [`Self::Strict`]
    /// - `"cap:<N>"` (`N >= 1`) -> [`Self::Cap`]
    /// - `"ratio:<M>"` (`M >= 1`) -> [`Self::Ratio`]
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        let normalized = value.trim().to_ascii_lowercase();
        match normalized.as_str() {
            "" | "elastic" | "on" | "true" | "1" => Some(Self::Elastic),
            "strict" | "off" | "false" | "0" => Some(Self::Strict),
            other => {
                if let Some(raw) = other.strip_prefix("cap:") {
                    let cap = raw.trim().parse::<u16>().ok().filter(|n| *n >= 1)?;
                    Some(Self::Cap(cap))
                } else if let Some(raw) = other.strip_prefix("ratio:") {
                    let ratio = raw.trim().parse::<u16>().ok().filter(|n| *n >= 1)?;
                    Some(Self::Ratio(ratio))
                } else {
                    None
                }
            }
        }
    }

    /// Computes the cgroup v2 `cpu.weight`, `cpu.max`, and `cpu.max.burst` for one sandbox.
    #[must_use]
    pub fn plan(self, allocated_vcpus: u16, booted_vcpus: u16, host_cpus: u16) -> CpuSharePlan {
        let booted = booted_vcpus.max(1);
        let allocated = allocated_vcpus.clamp(1, booted);
        let host_cap = (host_cpus.saturating_mul(3) / 4).max(1);
        let host_limit = host_cap.max(allocated);
        let burst_vcpus = match self {
            Self::Elastic => booted.min(host_limit),
            Self::Strict => allocated,
            Self::Cap(cap) => booted.min(cap.max(allocated)).min(host_limit),
            Self::Ratio(ratio) => {
                let factor = ratio.max(1);
                let target = allocated.saturating_mul(factor).max(factor);
                booted.min(target).min(host_limit)
            }
        };
        let quota_us = u64::from(burst_vcpus) * CPU_PERIOD_US;
        CpuSharePlan {
            allocated_vcpus: allocated,
            burst_vcpus,
            cpu_max: CpuMax {
                quota_us,
                period_us: CPU_PERIOD_US,
            },
            cpu_max_burst_us: quota_us,
            cpu_weight: cpu_weight_for_vcpus(allocated),
        }
    }
}

/// Complete cgroup v2 CPU scheduling parameters computed for a sandbox.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CpuSharePlan {
    /// Logical vCPU allocation clamped to `1..=booted_vcpus`.
    pub allocated_vcpus: u16,
    /// Effective `cpu.max` burst ceiling in whole vCPUs (`allocated_vcpus..=booted_vcpus`).
    pub burst_vcpus: u16,
    /// `cpu.max` quota and period.
    pub cpu_max: CpuMax,
    /// `cpu.max.burst` credit in microseconds (always `<= cpu_max.quota_us`).
    pub cpu_max_burst_us: u64,
    /// Proportional `cpu.weight` in `1..=10000`.
    pub cpu_weight: u32,
}

impl CpuSharePlan {
    /// Replaces `cpu_weight` with `weight`, clamped to the Linux cgroup v2 range `1..=10000`.
    #[must_use]
    pub const fn with_cpu_weight(mut self, weight: u32) -> Self {
        let clamped = if weight < CPU_WEIGHT_MIN {
            CPU_WEIGHT_MIN
        } else if weight > CPU_WEIGHT_MAX {
            CPU_WEIGHT_MAX
        } else {
            weight
        };
        self.cpu_weight = clamped;
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn elastic_mode_bursts_small_sandbox_to_boot_shape_on_32_thread_host() {
        let one = CpuBurstMode::Elastic.plan(1, 8, 32);
        assert_eq!(one.allocated_vcpus, 1);
        assert_eq!(one.burst_vcpus, 8);
        assert_eq!(one.cpu_weight, 100);
        assert_eq!(
            one.cpu_max,
            CpuMax {
                quota_us: 800_000,
                period_us: CPU_PERIOD_US,
            }
        );
        assert_eq!(one.cpu_max_burst_us, 800_000);

        let two = CpuBurstMode::Elastic.plan(2, 8, 32);
        assert_eq!(two.allocated_vcpus, 2);
        assert_eq!(two.burst_vcpus, 8);
        assert_eq!(two.cpu_weight, 200);
        assert_eq!(two.cpu_max.quota_us, 800_000);

        let eight = CpuBurstMode::Elastic.plan(8, 8, 32);
        assert_eq!(eight.allocated_vcpus, 8);
        assert_eq!(eight.burst_vcpus, 8);
        assert_eq!(eight.cpu_weight, 800);
        assert_eq!(eight.cpu_max.quota_us, 800_000);
    }

    #[test]
    fn elastic_mode_reserves_host_headroom_without_clamping_allocated_share() {
        // On an 8-thread host, host_cap = 6: a 2-vCPU sandbox bursts to 6, leaving 2 threads.
        let small = CpuBurstMode::Elastic.plan(2, 8, 8);
        assert_eq!(small.burst_vcpus, 6);
        assert_eq!(small.cpu_weight, 200);

        // An 8-vCPU sandbox on an 8-thread host still keeps its allocated 8 vCPUs.
        let full = CpuBurstMode::Elastic.plan(8, 8, 8);
        assert_eq!(full.burst_vcpus, 8);
        assert_eq!(full.cpu_weight, 800);

        // A tiny 2-thread host never clamps below allocated vCPUs.
        let tiny = CpuBurstMode::Elastic.plan(2, 2, 2);
        assert_eq!(tiny.burst_vcpus, 2);
        assert_eq!(tiny.cpu_weight, 200);
    }

    #[test]
    fn strict_mode_caps_cpu_max_at_allocated_vcpus_while_keeping_proportional_weight() {
        let two = CpuBurstMode::Strict.plan(2, 8, 32);
        assert_eq!(two.allocated_vcpus, 2);
        assert_eq!(two.burst_vcpus, 2);
        assert_eq!(two.cpu_weight, 200);
        assert_eq!(two.cpu_max.quota_us, 200_000);
        assert_eq!(two.cpu_max_burst_us, 200_000);
    }

    #[test]
    fn cap_and_ratio_modes_bound_burst_without_dropping_below_allocated() {
        let capped = CpuBurstMode::Cap(4).plan(1, 8, 32);
        assert_eq!(capped.burst_vcpus, 4);
        assert_eq!(capped.cpu_weight, 100);

        // A cap smaller than allocated still honors allocated vCPUs.
        let floor = CpuBurstMode::Cap(2).plan(6, 8, 32);
        assert_eq!(floor.burst_vcpus, 6);
        assert_eq!(floor.cpu_weight, 600);

        let ratio_one = CpuBurstMode::Ratio(4).plan(1, 8, 32);
        assert_eq!(ratio_one.burst_vcpus, 4);
        assert_eq!(ratio_one.cpu_weight, 100);
        let ratio_two = CpuBurstMode::Ratio(4).plan(2, 8, 32);
        assert_eq!(ratio_two.burst_vcpus, 8);
        let ratio_clamped = CpuBurstMode::Ratio(4).plan(4, 8, 32);
        assert_eq!(ratio_clamped.burst_vcpus, 8);

        // Host 75% cap applies to Ratio mode too (4-thread host -> host_cap = 3).
        let ratio_host_capped = CpuBurstMode::Ratio(4).plan(1, 8, 4);
        assert_eq!(ratio_host_capped.burst_vcpus, 3);
    }

    #[test]
    fn weight_scales_linearly_and_clamps_to_kernel_bounds() {
        assert_eq!(cpu_weight_for_vcpus(0), 100);
        assert_eq!(cpu_weight_for_vcpus(1), 100);
        assert_eq!(cpu_weight_for_vcpus(2), 200);
        assert_eq!(cpu_weight_for_vcpus(8), 800);
        assert_eq!(cpu_weight_for_vcpus(100), CPU_WEIGHT_MAX);
        assert_eq!(cpu_weight_for_vcpus(u16::MAX), CPU_WEIGHT_MAX);
    }

    #[test]
    fn eco_weight_override_keeps_burst_quota_and_clamps_bounds() {
        assert_eq!(CPU_WEIGHT_ECO, 50);
        let one = CpuBurstMode::Elastic
            .plan(1, 8, 32)
            .with_cpu_weight(CPU_WEIGHT_ECO);
        assert_eq!(one.cpu_weight, 50);
        assert_eq!(one.burst_vcpus, 8);
        assert_eq!(one.cpu_max.quota_us, 800_000);

        let eight = CpuBurstMode::Elastic
            .plan(8, 8, 32)
            .with_cpu_weight(CPU_WEIGHT_ECO);
        assert_eq!(eight.cpu_weight, 50);
        assert_eq!(eight.burst_vcpus, 8);

        assert_eq!(one.with_cpu_weight(0).cpu_weight, CPU_WEIGHT_MIN);
        assert_eq!(one.with_cpu_weight(u32::MAX).cpu_weight, CPU_WEIGHT_MAX);
    }

    #[test]
    fn mode_parser_handles_documented_forms_and_rejects_invalid_values() {
        assert_eq!(CpuBurstMode::parse(""), Some(CpuBurstMode::Elastic));
        assert_eq!(
            CpuBurstMode::parse(" Elastic "),
            Some(CpuBurstMode::Elastic)
        );
        assert_eq!(CpuBurstMode::parse("1"), Some(CpuBurstMode::Elastic));
        assert_eq!(CpuBurstMode::parse("strict"), Some(CpuBurstMode::Strict));
        assert_eq!(CpuBurstMode::parse("off"), Some(CpuBurstMode::Strict));
        assert_eq!(CpuBurstMode::parse("0"), Some(CpuBurstMode::Strict));
        assert_eq!(CpuBurstMode::parse("cap:8"), Some(CpuBurstMode::Cap(8)));
        assert_eq!(CpuBurstMode::parse("ratio:4"), Some(CpuBurstMode::Ratio(4)));
        assert_eq!(CpuBurstMode::parse("cap:0"), None);
        assert_eq!(CpuBurstMode::parse("ratio:0"), None);
        assert_eq!(CpuBurstMode::parse("cap:abc"), None);
        assert_eq!(CpuBurstMode::parse("unknown"), None);
    }
}
