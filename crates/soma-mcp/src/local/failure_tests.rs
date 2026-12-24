//! What a caller is told it may send again, and what a failed cleanup is called.

use super::*;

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

/// The identical stop succeeds after a stop that found an interrupted command, so only a stop
/// may send that failure again. Whether a mapped failure is retryable is this answer and nothing
/// else for the `Internal` kind an interruption maps to.
#[test]
fn only_a_stop_may_resend_after_an_interrupted_command() {
    assert_eq!(
        map_run_failure_kind(RunFailureKind::Interrupted),
        RuntimeFailureKind::Internal
    );
    assert!(stop_clears(RunFailureKind::Interrupted));
    assert!(!clears_on_its_own(RunFailureKind::Interrupted));
    assert!(!stop_clears(RunFailureKind::ObservationMismatch));
    assert!(!stop_clears(RunFailureKind::StateStore {
        kind: StateStoreFailureKind::Corrupt
    }));
}
