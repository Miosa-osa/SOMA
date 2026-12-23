use crate::{CleanupReason, MeasurementClass, OperationKind, TerminalStatus};

#[derive(Clone, Copy)]
pub(super) enum TerminationMode {
    Graceful,
    Forced,
    /// The backend reads the machine into a Suspension first, then it is cleaned up.
    Suspend,
}

impl TerminationMode {
    pub(super) const fn operation(self) -> OperationKind {
        match self {
            Self::Graceful => OperationKind::Stop,
            Self::Forced => OperationKind::Destroy,
            Self::Suspend => OperationKind::Suspend,
        }
    }

    /// Whether this termination may finish one that `interrupted` began and never completed.
    ///
    /// A destroy finishes any of them. A stop finishes a stop or a suspension, but never a destroy:
    /// that would record a sandbox its caller gave up as one that can be started again. A
    /// suspension finishes none, because the machine it would read may already be gone.
    pub(super) const fn may_finish(self, interrupted: OperationKind) -> bool {
        match self {
            Self::Forced => true,
            Self::Graceful => {
                matches!(interrupted, OperationKind::Stop | OperationKind::Suspend)
            }
            Self::Suspend => false,
        }
    }

    pub(super) const fn cleanup_reason(self) -> CleanupReason {
        match self {
            Self::Graceful => CleanupReason::GracefulStop,
            Self::Forced => CleanupReason::ForcedDestroy,
            Self::Suspend => CleanupReason::Suspended,
        }
    }

    pub(super) const fn terminal_status(self) -> TerminalStatus {
        match self {
            Self::Graceful => TerminalStatus::Stopped,
            Self::Forced => TerminalStatus::Destroyed,
            Self::Suspend => TerminalStatus::Suspended,
        }
    }

    pub(super) const fn measurement(self) -> MeasurementClass {
        match self {
            Self::Graceful => MeasurementClass::FacadeManagedStop,
            Self::Forced => MeasurementClass::FacadeManagedDestroy,
            Self::Suspend => MeasurementClass::FacadeManagedSuspend,
        }
    }

    pub(super) fn fingerprint(
        self,
        workload: &crate::WorkloadIdentity,
        instance_id: &crate::InstanceId,
    ) -> crate::RequestFingerprint {
        match self {
            Self::Graceful => crate::fingerprint::stop(workload, instance_id),
            Self::Forced => crate::fingerprint::destroy(workload, instance_id),
            Self::Suspend => crate::fingerprint::suspend(workload, instance_id),
        }
    }
}
