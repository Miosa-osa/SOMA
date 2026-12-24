//! What a destroy, and a repeat of the same create, do to a launch that is still in flight, and
//! what a destroy does to a record a launch left behind.

use std::{thread, time::Duration};

use soma::{
    DestroyMachineRequest, Engine, InstanceId, MachineLaunch, ManagedFailure, ManagedStateError,
    MemoryStateStore, StateStoreFailureKind, StopMachineRequest, TerminalStatus,
};

use crate::{
    fixtures::{FailingCasStore, instance, launch_request, operation},
    support::{Mode, TestBackend},
};

fn spawn_launch(
    backend: &TestBackend,
    store: &MemoryStateStore,
    instance: &InstanceId,
) -> thread::JoinHandle<Result<MachineLaunch, ManagedFailure>> {
    let (backend, store, instance) = (backend.clone(), store.clone(), instance.clone());
    thread::spawn(move || {
        Engine::with_state_store(backend, store)
            .launch_machine(launch_request(operation('1'), instance))
    })
}

fn cleanups(calls: &std::sync::Mutex<Vec<&'static str>>) -> usize {
    let calls = calls.lock().expect("call log poisoned");
    calls.iter().filter(|call| **call == "cleanup").count()
}

/// A destroy that arrived while the backend was still building the machine rolled back nothing,
/// recorded the Instance as destroyed, and left the machine the backend then built running under
/// no record. The launch holds the Instance turn, so the destroy waits for it and then releases
/// the machine that was built.
#[test]
fn a_destroy_during_a_launch_waits_for_it_and_releases_the_machine_it_built() {
    let (backend, calls) = TestBackend::new(Mode::Happy);
    let (launching, gate) = backend.clone().with_launch_gate();
    let store = MemoryStateStore::new();
    let instance = instance();
    let launcher = spawn_launch(&launching, &store, &instance);
    gate.wait_until_started();

    let mut engine = Engine::with_state_store(backend.clone(), store.clone());
    engine.bound_termination_wait(Duration::from_millis(50));
    let early =
        engine.destroy_machine(DestroyMachineRequest::new(operation('2'), instance.clone()));
    assert_eq!(
        early.expect_err("the launch still holds the Instance"),
        ManagedFailure::StateStore(StateStoreFailureKind::Conflict)
    );
    // The same create sent again does not roll back the machine a live launch is building.
    let repeat = Engine::with_state_store(backend, store)
        .launch_machine(launch_request(operation('1'), instance.clone()));
    assert_eq!(
        repeat.expect_err("the launch is in flight"),
        ManagedFailure::State(ManagedStateError::RecoveryRequired)
    );
    assert_eq!(cleanups(&calls), 0, "nothing is released under a launch");

    gate.release();
    launcher
        .join()
        .expect("launcher joins")
        .expect("the launch publishes its machine");
    let destroyed = engine
        .destroy_machine(DestroyMachineRequest::new(operation('2'), instance))
        .expect("destroy");
    assert_eq!(
        destroyed.receipt().terminal_status(),
        &TerminalStatus::Destroyed
    );
    assert_eq!(
        cleanups(&calls),
        1,
        "the machine the launch built is released"
    );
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
