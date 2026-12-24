//! What `retryable` promises, and what refuses a launch this process cannot host.
//!
//! `retryable` is read by clients as permission to send the identical request again. A condition
//! that no amount of asking can clear must therefore report `false`, or a well behaved client
//! loops against it forever. These cases are the ones that used to say otherwise.

use soma::{
    BackendFailureKind, FailurePhase, ManagedFailure, RunFailureKind, StateStoreFailureKind,
};
use soma_local::{LocalFailureKind, MachineHosting};

use crate::exit::ProcessExit;

use super::super::operation::stopped;
use super::{backend_failure_details, failure_details, local_failure, managed_failure, not_hosted};

#[path = "failure_tests/abandoned.rs"]
mod abandoned;

const INSTANCE: &str = "22222222222222222222222222222222";

fn instance() -> soma::InstanceId {
    soma::InstanceId::new(INSTANCE).expect("a valid instance identity")
}

#[test]
fn an_unavailable_backend_capability_is_not_retryable() {
    let (body, exit) =
        backend_failure_details(FailurePhase::Launch, BackendFailureKind::Unavailable);

    assert_eq!(body.code, "backend_unavailable");
    assert!(
        !body.retryable,
        "a capability this host does not have does not appear because the caller asked again"
    );
    assert_eq!(exit, ProcessExit::CapabilityUnavailable);
}

#[test]
fn an_unavailable_local_backend_is_not_retryable() {
    let execution = local_failure("run", LocalFailureKind::BackendUnavailable);
    let error = execution
        .response
        .error()
        .expect("a refusal carries an error");

    assert_eq!(error.code, "backend_unavailable");
    assert!(!error.retryable);
    assert_eq!(execution.exit, ProcessExit::CapabilityUnavailable);
}

#[test]
fn only_a_clearing_state_store_condition_is_retryable() {
    let permanent = [
        StateStoreFailureKind::Corrupt,
        StateStoreFailureKind::InvalidRecord,
        StateStoreFailureKind::UnsupportedVersion,
        StateStoreFailureKind::CapacityExceeded,
    ];

    for kind in permanent {
        let (body, _) = failure_details(RunFailureKind::StateStore { kind });
        assert_eq!(body.code, "state_store_failure");
        assert!(!body.retryable, "{kind:?} cannot clear on its own");

        let execution = managed_failure(
            "machine.launch",
            instance(),
            &ManagedFailure::StateStore(kind),
        );
        let error = execution
            .response
            .error()
            .expect("a refusal carries an error");
        assert!(!error.retryable, "{kind:?} cannot clear on its own");
    }

    for kind in [
        StateStoreFailureKind::Conflict,
        StateStoreFailureKind::Unavailable,
    ] {
        let (body, _) = failure_details(RunFailureKind::StateStore { kind });
        assert!(body.retryable, "{kind:?} clears without operator action");
    }
}

#[test]
fn a_state_store_that_cannot_be_opened_reports_its_own_condition() {
    let corrupt = local_failure(
        "run",
        LocalFailureKind::StateStore(StateStoreFailureKind::Corrupt),
    );
    let contended = local_failure(
        "run",
        LocalFailureKind::StateStore(StateStoreFailureKind::Conflict),
    );

    assert!(!corrupt.response.error().expect("an error").retryable);
    assert!(contended.response.error().expect("an error").retryable);
}

#[test]
fn a_launch_this_process_cannot_host_is_refused_rather_than_reported_ready() {
    let execution = not_hosted("machine.launch");
    let error = execution
        .response
        .error()
        .expect("a refusal carries an error");

    assert_eq!(execution.response.status(), "error");
    assert!(execution.response.result().is_none());
    assert_eq!(error.code, "machine_not_hosted");
    assert!(!error.retryable);
    assert!(error.message.contains("soma run"));
    assert_eq!(execution.exit, ProcessExit::CapabilityUnavailable);
}

#[test]
fn a_failed_cleanup_is_never_reported_as_the_guest_running_out_of_time() {
    for kind in [
        BackendFailureKind::Timeout,
        BackendFailureKind::Unavailable,
        BackendFailureKind::IsolationFailure,
    ] {
        let (body, exit) = failure_details(RunFailureKind::Backend {
            phase: FailurePhase::Cleanup,
            kind,
        });
        assert_eq!(body.code, "cleanup_incomplete");
        assert!(!body.retryable);
        assert_eq!(exit, ProcessExit::CleanupUncertain);
    }
}

/// A launch that a destroy or a stop claimed is over, and the identical create is then answered
/// with its recorded failure, so it is a conflict and never something to send again.
#[test]
fn a_launch_a_termination_claimed_is_a_settled_conflict() {
    let (body, exit) = failure_details(RunFailureKind::LaunchClaimed);

    assert_eq!(body.code, "state_conflict");
    assert!(!body.retryable);
    assert_eq!(exit, ProcessExit::Conflict);
}

/// The recovery that finds an interrupted command destroys the sandbox it ran in.
#[test]
fn an_interrupted_command_is_neither_retryable_nor_a_guest_exit() {
    let (body, exit) = failure_details(RunFailureKind::Interrupted);

    assert!(!body.retryable);
    assert_ne!(exit, ProcessExit::GuestNonzero);
}

/// A stop that finds a command its process abandoned is told to send the stop again, and the
/// identical stop is then answered as stopped. Both answers are the engine's own, read through the
/// function the command line answers every stop with, so this fails when the engine's answer, the
/// stop's own table, or the choice of that table for a stop changes.
#[test]
fn a_stop_told_to_send_again_is_recorded_when_it_is_sent_again() {
    let mut engine = abandoned::engine_after_an_abandoned_command();
    let stop = soma::StopMachineRequest::new(abandoned::operation('5'), instance());

    let first = stopped(
        "machine.stop",
        instance(),
        engine.stop_machine(stop.clone()),
    );
    let error = first.response.error().expect("a refusal carries an error");
    assert_eq!(error.code, "guest_interrupted");
    assert!(error.retryable, "the identical stop succeeds");
    assert!(
        first.response.receipt().is_some(),
        "the abandoned command's receipt is carried"
    );
    assert_eq!(first.exit, ProcessExit::BackendFailure);

    let again = stopped("machine.stop", instance(), engine.stop_machine(stop));
    assert!(again.response.error().is_none(), "the second stop is done");
    assert_eq!(again.exit, ProcessExit::Success);
    assert_eq!(
        again
            .response
            .receipt()
            .expect("a stop carries its receipt")
            .terminal_status(),
        &soma::TerminalStatus::Stopped
    );
}

/// The command itself finds the same thing and is told the opposite, because its sandbox was
/// released: the identical command can never run.
#[test]
fn a_command_that_finds_itself_abandoned_is_not_told_to_ask_again() {
    let mut engine = abandoned::engine_after_an_abandoned_command();

    let failure = engine
        .execute_machine(abandoned::abandoned_command())
        .expect_err("the command's process died");
    let first = managed_failure("machine.exec", instance(), &failure);
    let error = first.response.error().expect("a refusal carries an error");
    assert_eq!(error.code, "guest_interrupted");
    assert!(!error.retryable);

    let again = engine
        .execute_machine(abandoned::abandoned_command())
        .expect_err("asking again cannot run the command");
    let second = managed_failure("machine.exec", instance(), &again);
    assert!(!second.response.error().expect("an error").retryable);
}

/// Every backend addresses its machine by Instance identity from a process that need not be the
/// one that launched it: KVM through a host process on a socket named by the Instance, Docker and
/// Apple `container` through a runtime service holding a machine named after the Instance. This
/// test is what fails when a backend arrives that does not.
#[test]
fn every_backend_hands_back_an_identity_a_later_process_can_use() {
    for backend in [
        soma::BackendKind::LinuxKvm,
        soma::BackendKind::MacosVirtualization,
        soma::BackendKind::DockerContainer,
        soma::BackendKind::Remote,
    ] {
        assert_eq!(
            soma_local::machine_hosting(backend),
            MachineHosting::OutlivesProcess,
            "{backend:?} hands back an identity no later process can address"
        );
    }
}
