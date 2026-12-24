//! Running one command in a machine, and whose exit status came back.

use std::ffi::OsString;

use crate::{
    BackendError, CleanupState, CommandFailure, CommandFailureReason, ExecuteCommand,
    ExecutionResult, ExecutionStatus, InstanceId, Operation, OwnershipFailure, ProcessFailureKind,
};

use super::{MacOsBackend, one_shot::execution_result, ownership::OwnedInspection};

impl MacOsBackend {
    /// Executes a bounded command inside a running machine.
    ///
    /// Timeout, output-limit, signal, and post-spawn process-control uncertainty terminally
    /// invalidate the machine because stopping the host CLI does not prove the guest command
    /// stopped.
    ///
    /// The CLI exits non-zero for its own errors as well as for the command's, so a non-zero exit
    /// is the command's only when the machine is still running to have run it.
    ///
    /// # Errors
    ///
    /// Returns a typed error when the host-side command cannot be executed, and
    /// [`CommandFailureReason::MachineNotRunning`] when the machine was gone before it or ended
    /// under it.
    pub fn execute(&self, request: &ExecuteCommand) -> Result<ExecutionResult, BackendError> {
        self.ensure_host()?;
        let inspection = self
            .inspect_for_command(request.instance_id())
            .map_err(BackendError::command)?;
        let resources = inspection.resources;
        let mut arguments = vec![
            OsString::from("exec"),
            OsString::from(request.instance_id().container_name()),
            OsString::from(request.command().program()),
        ];
        arguments.extend(request.command().arguments().iter().map(OsString::from));
        match self
            .commands
            .execute_guest(Operation::Execute, arguments, request.limits())
        {
            Ok(output) if execution_requires_invalidation(output.status()) => {
                match self.force_delete_owned(request.instance_id()) {
                    Ok(cleanup) => Ok(execution_result(
                        request.instance_id().clone(),
                        output,
                        Some(CleanupState::Complete),
                        cleanup.resources.or(resources),
                        cleanup.published_ports,
                    )),
                    Err(cleanup) => Err(BackendError::CleanupFailed {
                        instance_id: request.instance_id().clone(),
                        primary_failed: true,
                        cleanup,
                    }),
                }
            }
            Ok(output) => {
                if !output.status().is_success() {
                    self.require_still_running(request.instance_id())
                        .map_err(BackendError::command)?;
                }
                Ok(execution_result(
                    request.instance_id().clone(),
                    output,
                    None,
                    resources,
                    None,
                ))
            }
            Err(failure) if failure_requires_invalidation(failure.reason()) => {
                match self.force_delete_owned(request.instance_id()) {
                    Ok(cleanup) => Err(BackendError::ManagedExecutionInvalidated {
                        instance_id: request.instance_id().clone(),
                        failure,
                        cleanup: CleanupState::Complete,
                        cleanup_published_ports: cleanup.published_ports,
                    }),
                    Err(cleanup) => Err(BackendError::CleanupFailed {
                        instance_id: request.instance_id().clone(),
                        primary_failed: true,
                        cleanup,
                    }),
                }
            }
            Err(failure) => Err(BackendError::command(failure)),
        }
    }

    fn require_still_running(&self, instance_id: &InstanceId) -> Result<(), CommandFailure> {
        if self.inspect_for_command(instance_id)?.is_running() {
            Ok(())
        } else {
            Err(machine_not_running())
        }
    }

    /// Inspects the machine a command is for; one that is gone cannot run it.
    fn inspect_for_command(
        &self,
        instance_id: &InstanceId,
    ) -> Result<OwnedInspection, CommandFailure> {
        self.inspect_owned(instance_id)
            .map_err(|failure| match failure.reason() {
                CommandFailureReason::Ownership(OwnershipFailure::MissingRecord) => {
                    machine_not_running()
                }
                _ => failure,
            })
    }
}

const fn machine_not_running() -> CommandFailure {
    CommandFailure::new(Operation::Execute, CommandFailureReason::MachineNotRunning)
}

const fn execution_requires_invalidation(status: ExecutionStatus) -> bool {
    matches!(
        status,
        ExecutionStatus::Signaled
            | ExecutionStatus::TimedOut
            | ExecutionStatus::OutputLimitExceeded
    )
}

const fn failure_requires_invalidation(reason: CommandFailureReason) -> bool {
    match reason {
        CommandFailureReason::Process(
            ProcessFailureKind::PipeUnavailable
            | ProcessFailureKind::ReadFailed
            | ProcessFailureKind::WaitFailed
            | ProcessFailureKind::KillFailed
            | ProcessFailureKind::ReaderPanicked,
        ) => true,
        CommandFailureReason::Status(status) => execution_requires_invalidation(status),
        CommandFailureReason::Process(
            ProcessFailureKind::ExecutableUnavailable
            | ProcessFailureKind::PermissionDenied
            | ProcessFailureKind::SpawnFailed,
        )
        | CommandFailureReason::Ownership(_)
        | CommandFailureReason::InvalidJson
        | CommandFailureReason::MissingVersionComponent
        | CommandFailureReason::RuntimeNotRunning
        | CommandFailureReason::MachineNotRunning => false,
    }
}
