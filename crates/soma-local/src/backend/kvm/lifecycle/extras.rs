//! Per-launch tuning and extra options passed into the resident KVM lifecycle.

use soma::{InstanceId, OperationId};

/// Opt-in per-launch performance tuning flags (all default to `false`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "each flag is an independent option of one launch"
)]
pub(in crate::backend::kvm) struct LaunchTuning {
    /// Omit host `fdatasync` on guest flush for `BlockRole::PrivateOverlay` only.
    pub(in crate::backend::kvm) ephemeral_writeback: bool,
    /// Back guest RAM and hotplug regions with `MADV_HUGEPAGE` on dedicated compute VMs.
    pub(in crate::backend::kvm) huge_pages: bool,
    /// Disable opportunistic CPU bursting (`cpu_tier == "dedicated"`).
    pub(in crate::backend::kvm) dedicated_cpu: bool,
    /// Half the fair CPU share under contention (`cpu_tier == "eco"`, ADR 0092).
    pub(in crate::backend::kvm) eco_cpu: bool,
    /// The machine's host must not end it for idleness (ADR 0090).
    pub(in crate::backend::kvm) keep_alive: bool,
    /// Refuse the launch instead of building a machine on demand (ADR 0090).
    ///
    /// Decided in the process that admits the launch, so it never crosses to a machine host.
    pub(in crate::backend::kvm) require_prepared: bool,
}

impl LaunchTuning {
    pub(in crate::backend::kvm) const fn from_request<P>(
        request: &soma::LaunchRequest<'_, P>,
    ) -> Self {
        Self {
            ephemeral_writeback: request.ephemeral_writeback(),
            huge_pages: request.huge_pages(),
            dedicated_cpu: request.dedicated_cpu(),
            eco_cpu: request.eco_cpu(),
            keep_alive: request.keep_alive(),
            require_prepared: request.require_prepared(),
        }
    }

    /// The refusal for a launch that required a prepared machine and was given none (ADR 0102).
    ///
    /// `always_on_demand` says the launch restores its own machine whatever the pool holds, which
    /// no refill changes; otherwise the pool had no machine for the shape just now.
    pub(in crate::backend::kvm) const fn unprepared(
        always_on_demand: bool,
    ) -> soma::BackendFailureKind {
        if always_on_demand {
            soma::BackendFailureKind::PreparedNotOffered
        } else {
            soma::BackendFailureKind::PreparedPoolShort
        }
    }

    /// The cgroup CPU limits a machine launched with this tuning gets for its allocation.
    ///
    /// Both jailed launch paths take the plan from here, so the tier a launch named cannot be
    /// dropped by one of them: the dedicated tier removes the burst and the eco tier halves the
    /// weight (ADR 0092).
    pub(in crate::backend::kvm) fn cpu_share(
        self,
        allocated_vcpus: u16,
        booted_vcpus: u16,
    ) -> soma_jail::CpuSharePlan {
        super::super::resize::burst::plan(allocated_vcpus, booted_vcpus, self.dedicated_cpu)
            .eco(self.eco_cpu)
    }
}

/// What a launch carries besides the Generation and the shape.
///
/// Gathered so that adding one more fact does not add one more argument to every launch.
pub(in crate::backend::kvm) struct LaunchExtras<'a> {
    /// The durable volume the host resolved, when the Generation declares one.
    pub(in crate::backend::kvm) volume: Option<soma::VolumeAttachment>,
    /// Whether the machine must hold a network whose egress can be opened after launch.
    pub(in crate::backend::kvm) windowed: bool,
    pub(in crate::backend::kvm) checkpoint: Option<(&'a InstanceId, &'a OperationId)>,
    /// The decrypted Suspension this launch resumes instead of the Generation's snapshot.
    pub(in crate::backend::kvm) resume: Option<std::path::PathBuf>,
    /// Opt-in ephemeral writeback and transparent hugepage tuning for this launch.
    pub(in crate::backend::kvm) tuning: LaunchTuning,
}

#[cfg(test)]
mod tests {
    use super::LaunchTuning;

    #[test]
    fn an_eco_launch_is_jailed_at_half_the_weight_with_the_shared_quota() {
        let shared = LaunchTuning::default().cpu_share(2, 4);
        let eco = LaunchTuning {
            eco_cpu: true,
            ..LaunchTuning::default()
        }
        .cpu_share(2, 4);

        assert_eq!(shared.cpu_weight, 200);
        assert_eq!(eco.cpu_weight, 100, "50 for each allocated vCPU");
        assert_eq!(eco.cpu_max, shared.cpu_max);
        assert_eq!(eco.cpu_max_burst_us, shared.cpu_max_burst_us);
    }
}
