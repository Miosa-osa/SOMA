//! What a destroy does to a record a launch left behind. What it does to a launch that is still
//! in flight is in `destroy_behind_launch`.

use soma::{
    DestroyMachineRequest, Engine, ManagedFailure, MemoryStateStore, StateStoreFailureKind,
    StopMachineRequest, TerminalStatus,
};

use crate::{
    fixtures::{FailingCasStore, instance, launch_request, operation},
    support::{Mode, TestBackend},
};

pub(super) fn cleanups(calls: &std::sync::Mutex<Vec<&'static str>>) -> usize {
    let calls = calls.lock().expect("call log poisoned");
    calls.iter().filter(|call| **call == "cleanup").count()
}

/// Another backend owns nothing of a launch it was never sent, and its answer read as a finished
/// rollback: the record became destroyed while the machine ran on.
#[test]
fn a_destroy_of_a_launch_left_launching_is_refused_to_another_backend() {
    // The first exchange of a fresh launch is the one that publishes its machine.
    let store = FailingCasStore::new([1]);
    let (backend, _) = TestBackend::new(Mode::Happy);
    Engine::with_state_store(backend, store.clone())
        .launch_machine(launch_request(operation('1'), instance()))
        .expect_err("the launch is left unfinished");

    let (other, calls) = TestBackend::new(Mode::OtherBackend);
    let refused = Engine::with_state_store(other, store.clone())
        .destroy_machine(DestroyMachineRequest::new(operation('2'), instance()));
    assert_eq!(
        refused.expect_err("another backend holds no machine of this launch"),
        ManagedFailure::StateStore(StateStoreFailureKind::Corrupt)
    );
    assert_eq!(
        cleanups(&calls),
        0,
        "the other backend is asked for nothing"
    );

    let (backend, calls) = TestBackend::new(Mode::Happy);
    let destroyed = Engine::with_state_store(backend, store)
        .destroy_machine(DestroyMachineRequest::new(operation('2'), instance()))
        .expect("the backend that launched it rolls it back");
    assert_eq!(
        destroyed.receipt().terminal_status(),
        &TerminalStatus::Destroyed
    );
    assert_eq!(cleanups(&calls), 1);
}

/// A launch that failed already released its host, so its destroy asks no backend for anything.
/// An engine of another backend is refused it all the same: it never ends a record of a backend
/// it is not.
#[test]
fn a_destroy_of_a_launch_that_failed_is_refused_to_another_backend() {
    let store = MemoryStateStore::new();
    let (failing, _) = TestBackend::new(Mode::LaunchFailure);
    Engine::with_state_store(failing, store.clone())
        .launch_machine(launch_request(operation('1'), instance()))
        .expect_err("the backend refuses the launch");

    let (other, calls) = TestBackend::new(Mode::OtherBackend);
    let refused = Engine::with_state_store(other, store.clone())
        .destroy_machine(DestroyMachineRequest::new(operation('2'), instance()));
    assert_eq!(
        refused.expect_err("the record names another backend"),
        ManagedFailure::StateStore(StateStoreFailureKind::Corrupt)
    );
    assert_eq!(cleanups(&calls), 0);

    let (backend, calls) = TestBackend::new(Mode::Happy);
    let destroyed = Engine::with_state_store(backend, store)
        .destroy_machine(DestroyMachineRequest::new(operation('2'), instance()))
        .expect("the backend the launch was sent to ends the record");
    assert_eq!(
        destroyed.receipt().terminal_status(),
        &TerminalStatus::Destroyed
    );
    assert_eq!(cleanups(&calls), 0, "the failed launch held nothing");
}

/// A destroy left unfinished is sent again under its own identity, and the repeat asks the
/// backend to release the machine. Another backend owns nothing of it and would say so, which
/// reads as a finished release of a machine that still runs.
#[test]
fn a_repeat_of_a_destroy_left_unfinished_is_refused_to_another_backend() {
    // Launch publishes on the first exchange and the destroy begins on the second; the third
    // would record the destroy as finished.
    let store = FailingCasStore::new([3]);
    let (backend, _) = TestBackend::new(Mode::Happy);
    let mut engine = Engine::with_state_store(backend, store.clone());
    engine
        .launch_machine(launch_request(operation('1'), instance()))
        .expect("launch");
    engine
        .destroy_machine(DestroyMachineRequest::new(operation('2'), instance()))
        .expect_err("the destroy is left unfinished");

    let (other, calls) = TestBackend::new(Mode::OtherBackend);
    let refused = Engine::with_state_store(other, store.clone())
        .destroy_machine(DestroyMachineRequest::new(operation('2'), instance()));
    assert_eq!(
        refused.expect_err("another backend holds no machine of this Instance"),
        ManagedFailure::StateStore(StateStoreFailureKind::Corrupt)
    );
    assert_eq!(
        cleanups(&calls),
        0,
        "the other backend is asked for nothing"
    );

    let destroyed = engine
        .destroy_machine(DestroyMachineRequest::new(operation('2'), instance()))
        .expect("the backend that launched it finishes the destroy");
    assert_eq!(
        destroyed.receipt().terminal_status(),
        &TerminalStatus::Destroyed
    );
}

/// A host that keeps an Instance's checkpoints sends its destroy as a stop under the destroy's
/// identity. When that stop died part way, the destroy sent again met its own identity on the
/// record and conflicted with it for good.
#[test]
fn a_destroy_finishes_a_stop_left_unfinished_under_its_own_identity() {
    // Launch publishes on the first exchange and the stop begins on the second; the third would
    // record the stop as finished.
    let store = FailingCasStore::new([3]);
    let (backend, _) = TestBackend::new(Mode::Happy);
    let mut engine = Engine::with_state_store(backend, store);
    engine
        .launch_machine(launch_request(operation('1'), instance()))
        .expect("launch");
    engine
        .stop_machine(StopMachineRequest::new(operation('2'), instance()))
        .expect_err("the stop is left unfinished");

    let destroyed = engine
        .destroy_machine(DestroyMachineRequest::new(operation('2'), instance()))
        .expect("the destroy adopts the stop left under its identity");
    assert_eq!(
        destroyed.receipt().terminal_status(),
        &TerminalStatus::Destroyed
    );
    let replayed = engine
        .destroy_machine(DestroyMachineRequest::new(operation('2'), instance()))
        .expect("the same destroy replays");
    assert_eq!(replayed.receipt(), destroyed.receipt());
}
