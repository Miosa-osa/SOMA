use crate::{
    BackendError, CleanupState, CommandFailureReason, ExecuteCommand, ExecutionStatus,
    ProcessFailureKind, process::ProcessOutput,
};

use super::super::fixtures::{
    backend, execution_limits, instance, output, owned_inspection, success,
};

#[test]
fn terminally_uncertain_managed_exec_force_deletes_the_owned_vm_and_reports_cleanup() {
    for status in [
        ExecutionStatus::TimedOut,
        ExecutionStatus::OutputLimitExceeded,
        ExecutionStatus::Signaled,
    ] {
        let (backend, runner) = backend([
            Ok(owned_inspection()),
            Ok(output(status, Vec::new(), Vec::new())),
            Ok(owned_inspection()),
            Ok(success(Vec::<u8>::new())),
        ]);
        let request = ExecuteCommand::new(
            instance(),
            crate::GuestCommand::new("/bin/sleep", ["infinity"]).expect("command"),
            execution_limits(65_536),
        );

        let result = backend
            .execute(&request)
            .expect("terminal cleanup succeeds");

        assert_eq!(result.status(), status);
        assert_eq!(result.cleanup(), Some(CleanupState::Complete));
        assert_eq!(
            runner
                .calls()
                .iter()
                .map(|call| call.arguments[0].as_str())
                .collect::<Vec<_>>(),
            ["inspect", "exec", "inspect", "delete"]
        );
    }
}

#[test]
fn managed_exec_read_failure_force_deletes_the_owned_vm_and_exposes_invalidation() {
    let (backend, runner) = backend([
        Ok(owned_inspection()),
        Err(ProcessFailureKind::ReadFailed),
        Ok(owned_inspection()),
        Ok(success(Vec::<u8>::new())),
    ]);
    let request = ExecuteCommand::new(
        instance(),
        crate::GuestCommand::new("/bin/sleep", ["infinity"]).expect("command"),
        execution_limits(65_536),
    );

    let error = backend
        .execute(&request)
        .expect_err("read failure cannot prove guest termination");

    assert!(matches!(
        error,
        BackendError::ManagedExecutionInvalidated {
            cleanup: CleanupState::Complete,
            ..
        }
    ));
    assert_eq!(
        runner
            .calls()
            .iter()
            .map(|call| call.arguments[0].as_str())
            .collect::<Vec<_>>(),
        ["inspect", "exec", "inspect", "delete"]
    );
}

/// The CLI's own exit status, for a container that was no longer there, was answered as the
/// command's.
#[test]
fn a_failed_command_is_the_commands_only_while_its_machine_runs() {
    let failed = ExecutionStatus::Exited { code: 1 };
    let execute = |after: ProcessOutput| {
        let (backend, _) = backend([
            Ok(owned_inspection()),
            Ok(output(failed, Vec::new(), Vec::new())),
            Ok(after),
        ]);
        backend.execute(&ExecuteCommand::new(
            instance(),
            crate::GuestCommand::new("/bin/false", [""; 0]).expect("command"),
            execution_limits(65_536),
        ))
    };

    let ran = execute(owned_inspection()).expect("the command's own status");
    assert_eq!((ran.status(), ran.cleanup()), (failed, None));

    let stopped = String::from_utf8(owned_inspection().stdout().to_vec())
        .expect("fixture")
        .replace("running", "stopped");
    for after in [success(stopped), success("[]")] {
        let error = execute(after).expect_err("no machine is left that could have run it");
        assert!(matches!(
            error,
            BackendError::Command { failure }
                if failure.reason() == CommandFailureReason::MachineNotRunning
        ));
    }
}

#[test]
fn a_command_for_a_machine_that_is_already_gone_is_not_sent_and_says_so() {
    let (backend, runner) = backend([Ok(success("[]"))]);

    let error = backend
        .execute(&ExecuteCommand::new(
            instance(),
            crate::GuestCommand::new("/bin/true", [""; 0]).expect("command"),
            execution_limits(65_536),
        ))
        .expect_err("no machine is there to run it");

    assert!(matches!(
        error,
        BackendError::Command { failure }
            if failure.reason() == CommandFailureReason::MachineNotRunning
    ));
    assert_eq!(runner.calls().len(), 1);
}
