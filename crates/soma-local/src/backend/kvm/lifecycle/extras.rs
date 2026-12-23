//! Per-launch tuning and extra options passed into the resident KVM lifecycle.

use soma::{CpuTier, InstanceId, OperationId};

/// Opt-in per-launch performance tuning flags (all default to off / `CpuTier::Shared`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(in crate::backend::kvm) struct LaunchTuning {
    /// Omit host `fdatasync` on guest flush for `BlockRole::PrivateOverlay` only.
    pub(in crate::backend::kvm) ephemeral_writeback: bool,
    /// Back guest RAM and hotplug regions with `MADV_HUGEPAGE` on dedicated compute VMs.
    pub(in crate::backend::kvm) huge_pages: bool,
    /// CPU scheduling tier (`shared`, `dedicated`, or `eco`).
    pub(in crate::backend::kvm) cpu_tier: CpuTier,
}

impl LaunchTuning {
    pub(in crate::backend::kvm) const fn from_request<P>(
        request: &soma::LaunchRequest<'_, P>,
    ) -> Self {
        Self {
            ephemeral_writeback: request.ephemeral_writeback(),
            huge_pages: request.huge_pages(),
            cpu_tier: request.cpu_tier(),
        }
    }
}

/// Serde `skip_serializing_if` predicate for wire fields carrying [`CpuTier`].
#[allow(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde skip_serializing_if passes a reference"
)]
pub(in crate::backend::kvm) const fn is_shared_tier(tier: &CpuTier) -> bool {
    tier.is_shared()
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
