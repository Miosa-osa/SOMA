use crate::{
    BackendError, CommandFailure, CommandFailureReason, CreateMachine, ExecutionStatus,
    ImageReference, MachineShape, Operation,
};

use super::{
    super::fixtures::{
        INSTANCE, backend, control_limits, execution_limits, instance, output, owned_inspection,
        success,
    },
    create_request,
};

#[test]
fn failed_create_attempts_force_cleanup() {
    let (backend, runner) = backend([
        Ok(output(
            ExecutionStatus::Exited { code: 125 },
            Vec::new(),
            Vec::new(),
        )),
        Ok(owned_inspection()),
        Ok(success(Vec::<u8>::new())),
    ]);
    let create = CreateMachine::new(
        instance(),
        ImageReference::new("node:22").expect("image"),
        MachineShape::new(1, 1_073_741_824).expect("shape"),
        crate::GuestCommand::new("/bin/sleep", ["infinity"]).expect("init command"),
        control_limits(),
    );

    backend
        .create(&create)
        .expect_err("failed create is not a Machine");

    assert_eq!(runner.calls().len(), 3);
    assert_eq!(runner.calls()[1].arguments[0], "inspect");
    assert_eq!(runner.calls()[2].arguments[0], "delete");
}

#[test]
fn a_refused_create_that_made_no_container_reports_its_own_failure() {
    for (status, refused) in [
        (ExecutionStatus::Exited { code: 125 }, true),
        // The runtime may still be making the container the inspection did not find.
        (ExecutionStatus::TimedOut, false),
    ] {
        let (backend, runner) = backend([
            Ok(output(status, Vec::new(), Vec::new())),
            Ok(success(b"[]".to_vec())),
        ]);

        let error = backend
            .create(&create_request())
            .expect_err("no container was made");

        if refused {
            assert_eq!(
                error,
                BackendError::Command {
                    failure: CommandFailure::new(
                        Operation::Create,
                        CommandFailureReason::Status(status),
                    ),
                }
            );
        } else {
            assert!(matches!(error, BackendError::CleanupFailed { .. }));
        }
        assert_eq!(runner.calls().len(), 2);
    }
}

#[test]
fn create_collision_never_deletes_a_container_without_exact_soma_ownership() {
    let unowned = format!(
        r#"[{{"configuration":{{"id":"soma-{INSTANCE}","labels":{{"owner":"someone-else"}}}},"id":"soma-{INSTANCE}"}}]"#
    );
    let (backend, runner) = backend([
        Ok(output(
            ExecutionStatus::Exited { code: 125 },
            Vec::new(),
            Vec::new(),
        )),
        Ok(success(unowned.into_bytes())),
    ]);

    backend
        .create(&create_request())
        .expect_err("name collision is not owned cleanup authority");

    let calls = runner.calls();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].arguments[0], "create");
    assert_eq!(calls[1].arguments[0], "inspect");
    assert!(!calls.iter().any(|call| call.arguments[0] == "delete"));
}

/// Both containers carry the label of the Instance, because the caller named the same one.
#[test]
fn a_create_over_a_container_of_another_launch_leaves_it_alone() {
    let made_by = |mark: &str| {
        let labels =
            format!(r#""io.miosa.soma.instance":"{INSTANCE}","io.miosa.soma.launch":"{mark}""#);
        success(
            format!(
                r#"[{{"configuration":{{"id":"soma-{INSTANCE}","labels":{{{labels}}}}},"id":"soma-{INSTANCE}"}}]"#
            )
            .into_bytes(),
        )
    };
    let refused = || output(ExecutionStatus::Exited { code: 1 }, Vec::new(), Vec::new());
    let request = create_request().with_launch("two".to_owned());

    let (over_another, runner) = backend([Ok(refused()), Ok(made_by("one"))]);
    assert_eq!(
        over_another.create(&request).expect_err("in use"),
        BackendError::InstanceInUse {
            instance_id: instance()
        }
    );
    let calls = runner.calls();
    assert!(
        calls[0]
            .arguments
            .contains(&"io.miosa.soma.launch=two".to_owned())
    );
    assert!(!calls.iter().any(|call| call.arguments[0] == "delete"));

    let (over_its_own, runner) = backend([
        Ok(refused()),
        Ok(made_by("two")),
        Ok(made_by("two")),
        Ok(success(Vec::<u8>::new())),
    ]);
    over_its_own.create(&request).expect_err("refused");
    assert_eq!(runner.calls().last().expect("calls").arguments[0], "delete");
}

#[test]
fn terminal_managed_exec_returns_cleanup_uncertainty_when_delete_fails() {
    let (backend, _) = backend([
        Ok(owned_inspection()),
        Ok(output(ExecutionStatus::TimedOut, Vec::new(), Vec::new())),
        Ok(owned_inspection()),
        Ok(output(
            ExecutionStatus::Exited { code: 1 },
            Vec::new(),
            Vec::new(),
        )),
    ]);
    let request = crate::ExecuteCommand::new(
        instance(),
        crate::GuestCommand::new("/bin/sleep", ["infinity"]).expect("command"),
        execution_limits(65_536),
    );

    let error = backend
        .execute(&request)
        .expect_err("terminal execution without deletion proof is uncertain");

    assert!(matches!(
        error,
        BackendError::CleanupFailed {
            primary_failed: true,
            ..
        }
    ));
}
