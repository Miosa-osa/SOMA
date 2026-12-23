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
