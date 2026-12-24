//! What a caller is told it may send again, and what a failed cleanup is called.

use super::*;

#[path = "failure_tests/abandoned.rs"]
mod abandoned;

#[test]
fn only_a_store_condition_that_clears_is_retryable() {
    for (kind, retryable) in [
        (StateStoreFailureKind::Conflict, true),
        (StateStoreFailureKind::Unavailable, true),
        (StateStoreFailureKind::Corrupt, false),
        (StateStoreFailureKind::InvalidRecord, false),
        (StateStoreFailureKind::UnsupportedVersion, false),
        (StateStoreFailureKind::CapacityExceeded, false),
    ] {
        let failure = map_managed_failure(&ManagedFailure::StateStore(kind));
        assert_eq!(failure.retryable(), retryable, "{kind:?}");
    }
}

/// A launch that a destroy or a stop claimed is over, and the identical create is then answered
/// with its recorded failure, so it is a conflict a caller is not told to send again.
#[test]
fn a_launch_a_termination_claimed_is_a_settled_conflict() {
    let kind = RunFailureKind::LaunchClaimed;
    assert_eq!(map_run_failure_kind(kind), RuntimeFailureKind::Conflict);
    assert!(!clears_on_its_own(kind));
    assert!(!RuntimeFailure::new(RuntimeFailureKind::Conflict).retryable());
}

#[test]
fn a_cleanup_that_timed_out_is_a_cleanup_failure() {
    assert_eq!(
        map_run_failure_kind(RunFailureKind::Backend {
            phase: FailurePhase::Cleanup,
            kind: BackendFailureKind::Timeout,
        }),
        RuntimeFailureKind::CleanupIncomplete
    );
}

/// A stop that finds a command its process abandoned is told it may be sent again, and the
/// identical stop is then answered as stopped. Both answers are the engine's own, read through the
/// function the server answers every stop with, so this fails when the engine's answer, the stop's
/// own table, or the choice of that table for a stop changes.
#[test]
fn a_stop_told_it_may_be_sent_again_is_recorded_when_it_is() {
    let mut engine = abandoned::engine_after_an_abandoned_command();
    let stop = soma::StopMachineRequest::new(abandoned::operation('5'), abandoned::instance());

    let reported = super::super::stopped(abandoned::instance(), engine.stop_machine(stop.clone()))
        .expect_err("the first stop finds the abandoned command");
    assert_eq!(reported.kind(), RuntimeFailureKind::Internal);
    assert!(reported.retryable(), "the identical stop succeeds");
    assert!(
        reported.receipt().is_some(),
        "the abandoned command's receipt is carried"
    );

    let again = super::super::stopped(abandoned::instance(), engine.stop_machine(stop))
        .expect("the stop the caller was told it may send again is recorded");
    let crate::RuntimeResponse::Stop(stopped) = again else {
        panic!("a stop is answered as a stop");
    };
    assert_eq!(stopped.state(), crate::MachineState::Stopped);
}

/// The command itself finds the same thing and is told the opposite, because its sandbox was
/// released: the identical command can never run.
#[test]
fn a_command_that_finds_itself_abandoned_is_not_told_to_ask_again() {
    let mut engine = abandoned::engine_after_an_abandoned_command();

    let failure = engine
        .execute_machine(abandoned::abandoned_command())
        .expect_err("the command's process died");
    let reported = map_managed_failure(&failure);
    assert_eq!(reported.kind(), RuntimeFailureKind::Internal);
    assert!(!reported.retryable());

    let again = engine
        .execute_machine(abandoned::abandoned_command())
        .expect_err("asking again cannot run the command");
    assert!(!map_managed_failure(&again).retryable());
}

/// A command and a terminal call whose turn never came did nothing, so the identical call may be
/// sent again. It was answered as a conflict, which says that it may not.
#[test]
fn a_call_the_sandbox_was_too_busy_for_may_be_sent_again() {
    let busy = map_managed_failure(&ManagedFailure::Backend(BackendFailureKind::MachineBusy));
    assert_eq!(busy.kind(), RuntimeFailureKind::Busy);
    assert!(busy.retryable());
    let command = RunFailureKind::Backend {
        phase: FailurePhase::Command,
        kind: BackendFailureKind::MachineBusy,
    };
    assert_eq!(map_run_failure_kind(command), RuntimeFailureKind::Busy);
    assert!(clears_on_its_own(command));
}
