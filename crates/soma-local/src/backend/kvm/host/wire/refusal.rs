//! The refusal a machine host answers a launch with.

use serde::{Deserialize, Serialize};
use soma::BackendFailureKind;

/// A backend refusal in a form that crosses a process boundary.
///
/// `BackendFailureKind` carries no timing, and the timing a caller reads belongs to the clock of
/// the process it asked, so only the kind travels.
#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(in crate::backend::kvm::host) enum Refusal {
    Unsupported,
    Unavailable,
    ResourceConflict,
    SandboxPaused,
    WorkloadRejected,
    ShapeMisfit,
    CapacityExhausted,
    VolumeBusy,
    PreparedPoolShort,
    PreparedNotOffered,
    CheckpointIncompatible,
    GuestAgentOutdated,
    IsolationFailure,
    GuestFailure,
    Timeout,
    OutputLimit,
    CleanupFailure,
}

impl From<BackendFailureKind> for Refusal {
    fn from(kind: BackendFailureKind) -> Self {
        match kind {
            BackendFailureKind::Unsupported => Self::Unsupported,
            // A host never says it is busy: a caller finds that out before it sends a request.
            BackendFailureKind::Unavailable | BackendFailureKind::MachineBusy => Self::Unavailable,
            BackendFailureKind::ResourceConflict => Self::ResourceConflict,
            BackendFailureKind::SandboxPaused => Self::SandboxPaused,
            BackendFailureKind::WorkloadRejected => Self::WorkloadRejected,
            BackendFailureKind::ShapeMisfit => Self::ShapeMisfit,
            BackendFailureKind::CapacityExhausted => Self::CapacityExhausted,
            BackendFailureKind::VolumeBusy => Self::VolumeBusy,
            BackendFailureKind::PreparedPoolShort => Self::PreparedPoolShort,
            BackendFailureKind::PreparedNotOffered => Self::PreparedNotOffered,
            BackendFailureKind::CheckpointIncompatible => Self::CheckpointIncompatible,
            BackendFailureKind::GuestAgentOutdated => Self::GuestAgentOutdated,
            BackendFailureKind::IsolationFailure => Self::IsolationFailure,
            BackendFailureKind::GuestFailure => Self::GuestFailure,
            BackendFailureKind::Timeout => Self::Timeout,
            BackendFailureKind::OutputLimit => Self::OutputLimit,
            BackendFailureKind::CleanupFailure => Self::CleanupFailure,
        }
    }
}

impl From<Refusal> for BackendFailureKind {
    fn from(refusal: Refusal) -> Self {
        match refusal {
            Refusal::Unsupported => Self::Unsupported,
            Refusal::Unavailable => Self::Unavailable,
            Refusal::ResourceConflict => Self::ResourceConflict,
            Refusal::SandboxPaused => Self::SandboxPaused,
            Refusal::WorkloadRejected => Self::WorkloadRejected,
            Refusal::ShapeMisfit => Self::ShapeMisfit,
            Refusal::CapacityExhausted => Self::CapacityExhausted,
            Refusal::VolumeBusy => Self::VolumeBusy,
            Refusal::PreparedPoolShort => Self::PreparedPoolShort,
            Refusal::PreparedNotOffered => Self::PreparedNotOffered,
            Refusal::CheckpointIncompatible => Self::CheckpointIncompatible,
            Refusal::GuestAgentOutdated => Self::GuestAgentOutdated,
            Refusal::IsolationFailure => Self::IsolationFailure,
            Refusal::GuestFailure => Self::GuestFailure,
            Refusal::Timeout => Self::Timeout,
            Refusal::OutputLimit => Self::OutputLimit,
            Refusal::CleanupFailure => Self::CleanupFailure,
        }
    }
}
