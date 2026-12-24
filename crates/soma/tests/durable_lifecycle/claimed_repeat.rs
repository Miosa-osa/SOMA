//! A termination that marks the repeat of a create, over the record an earlier attempt of the same
//! create left launching.

use std::{thread, time::Duration};

use soma::{
    DestroyMachineRequest, Engine, LaunchMachineRequest, MachineLaunch, ManagedFailure,
    ManagedStateError, MemoryStateStore, RunFailureKind, StateStoreFailureKind, TerminalStatus,
};

use crate::{
    fixtures::{execute_request, instance, launch_request, operation},
    support::{CallGate, Mode, TestBackend},
};

fn create() -> LaunchMachineRequest {
    launch_request(operation('1'), instance())
}

fn destroy() -> DestroyMachineRequest {
    DestroyMachineRequest::new(operation('2'), instance())
}

/// Leaves create 1 launching: its rollback did not release everything.
fn left_launching() -> MemoryStateStore {
    let store = MemoryStateStore::new();
    let (backend, _) = TestBackend::new(Mode::RollbackIncomplete);
    Engine::with_state_store(backend, store.clone())
        .launch_machine(create())
        .expect_err("the launch is left unfinished");
    store
}

/// Sends `request` through `backend`, marks its record once `gate` holds it, and lets it go on.
fn marked_at(
    (backend, gate): (TestBackend, CallGate),
    store: &MemoryStateStore,
    request: LaunchMachineRequest,
) -> Result<MachineLaunch, ManagedFailure> {
    let launcher = {
        let store = store.clone();
        thread::spawn(move || Engine::with_state_store(backend, store).launch_machine(request))
    };
    gate.wait_until_started();
    let mut engine = destroyer(store);
    engine.bound_termination_wait(Duration::from_millis(60));
    assert_eq!(
        engine.destroy_machine(destroy()).expect_err("held"),
        ManagedFailure::StateStore(StateStoreFailureKind::Conflict)
    );
    gate.release();
    launcher.join().expect("launcher joins")
}

fn destroyer(store: &MemoryStateStore) -> Engine<TestBackend, MemoryStateStore> {
    let (backend, _) = TestBackend::new(Mode::Happy);
    Engine::with_state_store(backend, store.clone())
}

/// The record says the launch is over, so a command is refused for good and a destroy ends it.
fn is_over(store: &MemoryStateStore) {
    let mut engine = destroyer(store);
    assert_eq!(
        engine
            .execute_machine(execute_request(operation('4'), instance()))
            .expect_err("no machine was published"),
        ManagedFailure::State(ManagedStateError::MachineStopped)
    );
    let destroyed = engine.destroy_machine(destroy()).expect("destroy");
    assert_eq!(
        destroyed.receipt().terminal_status(),
        &TerminalStatus::Destroyed
    );
}

/// The mark lands while the repeat rolls the first attempt back. The repeat answered the raw
/// store conflict and left the record launching and marked, which no launch is admitted over.
#[test]
fn a_mark_that_lands_during_the_rollback_of_a_repeat_settles_it_as_claimed() {
    let store = left_launching();
    let (backend, calls) = TestBackend::new(Mode::Happy);

    let Err(ManagedFailure::Operation(failure)) =
        marked_at(backend.with_cleanup_gate(), &store, create())
    else {
        panic!("the claimed repeat answers with its receipt");
    };

    assert_eq!(failure.kind(), RunFailureKind::LaunchClaimed);
    assert!(
        !calls.lock().expect("call log poisoned").contains(&"launch"),
        "nothing is built for a launch that was claimed"
    );
    is_over(&store);
}

/// A repeat refused for want of a prepared machine keeps its record launching so it is admitted
/// again. Nothing is admitted over a marked record, so there it is ended instead.
#[test]
fn a_marked_repeat_that_built_nothing_ends_its_record() {
    let store = left_launching();
    let (backend, _) = TestBackend::new(Mode::Happy);

    marked_at(
        backend.with_launch_gate(),
        &store,
        create().with_require_prepared(true),
    )
    .expect_err("no prepared machine");

    is_over(&store);
}
