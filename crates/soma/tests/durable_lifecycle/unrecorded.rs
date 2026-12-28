//! A launch whose machine came up and could not be put on record.

use soma::{Engine, LaunchSettlement, ManagedFailure, RunFailureKind, StateStoreFailureKind};

use crate::{
    fixtures::{FailingCasStore, instance, operation},
    settlement::{request, stopped},
    support::{Mode, TestBackend},
};

const UNRECORDED: RunFailureKind = RunFailureKind::StateStore {
    kind: StateStoreFailureKind::Unavailable,
};

/// The caller was told that the start failed, and the machine ran on under it.
#[test]
fn a_launch_that_cannot_be_recorded_leaves_no_machine() {
    // The first exchange of a fresh launch is the one that publishes its machine, and the next one
    // records its end.
    for (store, ended) in [
        (FailingCasStore::new([1]), true),
        // The write failed after it had put the running machine on record.
        (FailingCasStore::after_writing([1]), true),
        (FailingCasStore::new([1, 2, 3, 4, 5, 6, 7, 8]), false),
    ] {
        let (backend, calls) = TestBackend::new(Mode::Happy);
        let mut engine = Engine::with_state_store(backend, store);

        let failed = engine.launch_machine(request('3'));

        assert!(
            matches!(failed, Err(ManagedFailure::Operation(failure)) if failure.kind() == UNRECORDED)
        );
        assert_eq!(
            *calls.lock().expect("call log poisoned"),
            ["resolve", "launch", "cleanup"]
        );
        assert_eq!(
            engine.launch_settlement(&instance(), &operation('3')),
            Ok(LaunchSettlement::Unsettled),
            "its guest may have run"
        );
        if ended {
            assert!(engine.list_machines().expect("listing").is_empty());
            engine
                .launch_machine(request('4'))
                .expect("the identity is free for another launch");
        }
    }
}

#[test]
fn a_start_that_cannot_be_recorded_leaves_the_sandbox_stopped_as_it_was() {
    // The launch, the two writes of the stop and the start's own; the fifth would publish it.
    let store = FailingCasStore::new([5]);
    stopped(&store);
    let (backend, calls) = TestBackend::new(Mode::Happy);
    let mut engine = Engine::with_state_store(backend, store);

    engine
        .restore_machine(request('3'), &operation('a'))
        .expect_err("the start is not recorded");

    assert_eq!(
        calls.lock().expect("call log poisoned").last(),
        Some(&"cleanup")
    );
    engine
        .restore_machine(request('4'), &operation('a'))
        .expect("the stopped sandbox starts again");
}
