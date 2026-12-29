use soma::{BackendFailure, BackendFailureKind, EffectivePortPublication, OperationId};
use soma_macos::{
    BackendError, CommandFailureReason, ExecutionStatus, InstanceId, OwnershipFailure,
    ProcessFailureKind, PublishedPort,
};

use super::{adapter::MacBackend, config::control_limits, network::verify_released};

impl MacBackend {
    pub(super) fn rollback(
        &mut self,
        operation: &OperationId,
        key: &str,
        instance: InstanceId,
        publications: &[EffectivePortPublication],
        primary: &BackendError,
    ) -> BackendFailure {
        let kind = backend_failure_kind(primary);
        self.rollback_kind(operation, key, instance, publications, kind)
    }

    pub(super) fn rollback_kind(
        &mut self,
        operation: &OperationId,
        key: &str,
        instance: InstanceId,
        publications: &[EffectivePortPublication],
        kind: BackendFailureKind,
    ) -> BackendFailure {
        match self.backend.delete(instance, control_limits()) {
            Ok(_) if verify_released(publications).is_ok() => {
                self.already_cleaned.insert(key.to_owned());
                self.failure(operation, kind)
            }
            // Nothing is left to remove, and the release that follows says so for itself.
            Err(error) if proves_absent(&error) && verify_released(publications).is_ok() => {
                self.failure(operation, kind)
            }
            Ok(_) | Err(_) => self.failure(operation, BackendFailureKind::CleanupFailure),
        }
    }

    pub(super) fn map_error(
        &mut self,
        operation: &OperationId,
        error: &BackendError,
    ) -> BackendFailure {
        self.failure(operation, backend_failure_kind(error))
    }

    pub(super) fn failure(
        &mut self,
        operation: &OperationId,
        kind: BackendFailureKind,
    ) -> BackendFailure {
        BackendFailure::new(kind, self.clocks.elapsed_ns(operation))
    }

    /// Refuses an operation this backend has no machine to perform against.
    ///
    /// This backend's machines do not outlive the process that launched them, so there is no
    /// later call that could address one. Answering a filesystem request here would have to
    /// invent a machine, so it refuses instead.
    pub(crate) fn unsupported(&mut self, operation: &OperationId) -> BackendFailure {
        self.failure(operation, BackendFailureKind::Unsupported)
    }
}

pub(super) fn error_proved_invalidation(error: &BackendError) -> bool {
    matches!(error, BackendError::ManagedExecutionInvalidated { .. })
}

pub(super) fn invalidation_cleanup_ports(error: &BackendError) -> Option<&[PublishedPort]> {
    match error {
        BackendError::ManagedExecutionInvalidated {
            cleanup_published_ports,
            ..
        } => cleanup_published_ports.as_deref(),
        _ => None,
    }
}

/// Whether the runtime answered that it holds no container under the name it was asked for.
pub(super) const fn proves_absent(error: &BackendError) -> bool {
    match error {
        BackendError::Command { failure } => matches!(
            failure.reason(),
            CommandFailureReason::Ownership(OwnershipFailure::MissingRecord)
        ),
        _ => false,
    }
}

/// The failure of a command that could only be stopped by deleting its machine.
///
/// A status would say the machine lived to report it, and its record would stay active over a
/// machine that is gone.
pub(super) const fn stopped_with_its_machine(status: ExecutionStatus) -> BackendFailureKind {
    command_failure_kind(CommandFailureReason::Status(status))
}

const fn backend_failure_kind(error: &BackendError) -> BackendFailureKind {
    match error {
        BackendError::UnsupportedHost | BackendError::UnsupportedVersion { .. } => {
            BackendFailureKind::Unsupported
        }
        BackendError::InstanceInUse { .. } => BackendFailureKind::ResourceConflict,
        BackendError::ImageResolution { .. } => BackendFailureKind::WorkloadRejected,
        BackendError::CleanupFailed { .. } => BackendFailureKind::CleanupFailure,
        BackendError::ManagedExecutionInvalidated { failure, .. }
        | BackendError::Command { failure } => command_failure_kind(failure.reason()),
    }
}

const fn command_failure_kind(reason: CommandFailureReason) -> BackendFailureKind {
    match reason {
        CommandFailureReason::Status(ExecutionStatus::TimedOut) => BackendFailureKind::Timeout,
        CommandFailureReason::Status(ExecutionStatus::OutputLimitExceeded) => {
            BackendFailureKind::OutputLimit
        }
        CommandFailureReason::Process(
            ProcessFailureKind::ExecutableUnavailable
            | ProcessFailureKind::PermissionDenied
            | ProcessFailureKind::SpawnFailed,
        )
        | CommandFailureReason::MachineNotRunning => BackendFailureKind::Unavailable,
        CommandFailureReason::Process(_)
        | CommandFailureReason::Status(_)
        | CommandFailureReason::Ownership(_)
        | CommandFailureReason::InvalidJson
        | CommandFailureReason::MissingVersionComponent
        | CommandFailureReason::RuntimeNotRunning => BackendFailureKind::IsolationFailure,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_stopped_with_its_machine_is_a_failure_that_names_why() {
        assert_eq!(
            stopped_with_its_machine(ExecutionStatus::TimedOut),
            BackendFailureKind::Timeout
        );
        assert_eq!(
            stopped_with_its_machine(ExecutionStatus::OutputLimitExceeded),
            BackendFailureKind::OutputLimit
        );
    }
}
