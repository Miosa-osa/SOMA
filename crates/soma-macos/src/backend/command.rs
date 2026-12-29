use std::{ffi::OsString, path::PathBuf, sync::Arc, time::Duration};

use crate::{
    CommandFailure, CommandFailureReason, ControlLimits, ExecutionLimits, Operation,
    ProcessFailureKind,
    process::{
        Interrupt, ProcessInvocation, ProcessOutput, ProcessRunner, SystemProcessRunner,
        constrain_output,
    },
};

pub(super) struct CommandExecutor {
    executable: PathBuf,
    runner: Arc<dyn ProcessRunner>,
}

impl CommandExecutor {
    pub(super) fn system(executable: PathBuf, interrupt: Interrupt) -> Self {
        Self::new(executable, Arc::new(SystemProcessRunner { interrupt }))
    }

    pub(super) fn with_interrupt(self, interrupt: Interrupt) -> Self {
        Self::system(self.executable, interrupt)
    }

    pub(super) const fn new(executable: PathBuf, runner: Arc<dyn ProcessRunner>) -> Self {
        Self { executable, runner }
    }

    pub(super) fn execute(
        &self,
        operation: Operation,
        arguments: Vec<OsString>,
        timeout_millis: u64,
        output_bytes: u64,
    ) -> Result<ProcessOutput, CommandFailure> {
        let output_limit = usize::try_from(output_bytes).unwrap_or(usize::MAX);
        let invocation = ProcessInvocation::new(
            self.executable.clone(),
            arguments,
            Duration::from_millis(timeout_millis),
            output_limit,
        )
        // Nothing is left half done by these two: a pull can be repeated, and a command that was
        // ended takes its machine with it.
        .interruptible(matches!(
            operation,
            Operation::PullImage | Operation::Execute
        ));
        let output = self
            .runner
            .run(&invocation)
            .map_err(|kind| process_command_failure(operation, kind))?;
        Ok(constrain_output(output, output_limit))
    }

    pub(super) fn execute_guest(
        &self,
        operation: Operation,
        arguments: Vec<OsString>,
        limits: ExecutionLimits,
    ) -> Result<ProcessOutput, CommandFailure> {
        self.execute(
            operation,
            arguments,
            limits.timeout_millis(),
            limits.output_bytes(),
        )
    }

    pub(super) fn execute_control(
        &self,
        operation: Operation,
        arguments: Vec<OsString>,
        limits: ControlLimits,
    ) -> Result<ProcessOutput, CommandFailure> {
        self.execute(
            operation,
            arguments,
            limits.timeout_millis(),
            limits.output_bytes(),
        )
    }
}

fn process_command_failure(operation: Operation, kind: ProcessFailureKind) -> CommandFailure {
    CommandFailure::new(operation, CommandFailureReason::Process(kind))
}
