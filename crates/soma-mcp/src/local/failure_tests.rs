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
/// identical stop is then recorded. The failure is the engine's own, so this fails when either
/// the answer or what the answer promises changes.
#[test]
fn a_stop_told_it_may_be_sent_again_is_recorded_when_it_is() {
    let mut engine = abandoned::engine_after_an_abandoned_command();
    let stop = soma::StopMachineRequest::new(abandoned::operation('5'), abandoned::instance());

    let failure = engine
        .stop_machine(stop.clone())
        .expect_err("the first stop finds the abandoned command");
    let reported = map_stop_failure(&failure);
    assert_eq!(reported.kind(), RuntimeFailureKind::Internal);
    assert!(reported.retryable(), "the identical stop succeeds");
    assert!(
        reported.receipt().is_some(),
        "the abandoned command's receipt is carried"
    );

    let stopped = engine
        .stop_machine(stop)
        .expect("the stop the caller was told it may send again is recorded");
    assert_eq!(
        stopped.receipt().terminal_status(),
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
    let reported = map_managed_failure(&failure);
    assert_eq!(reported.kind(), RuntimeFailureKind::Internal);
    assert!(!reported.retryable());

    let again = engine
        .execute_machine(abandoned::abandoned_command())
        .expect_err("asking again cannot run the command");
    assert!(!map_managed_failure(&again).retryable());
}
