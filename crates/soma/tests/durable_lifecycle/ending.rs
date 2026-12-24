//! Ending an Instance that a command holds, from an engine that cannot wait for it.

use std::{
    thread,
    time::{Duration, Instant},
};

use soma::{
    DestroyMachineRequest, Engine, InspectMachineRequest, InstanceId, ManagedFailure,
    MemoryStateStore, StateStoreFailureKind, StopMachineRequest, TerminalStatus,
};

use crate::{
    fixtures::{execute_request, instance, launch_request, operation},
    support::{CallGate, Mode, TestBackend},
};

/// Launches one Instance and leaves a command running on it until the returned gate is released.
fn running_a_command(
    backend: &TestBackend,
    store: &MemoryStateStore,
) -> (
    InstanceId,
    CallGate,
    thread::JoinHandle<Result<soma::MachineExecution, ManagedFailure>>,
) {
    let instance = instance();
    Engine::with_state_store(backend.clone(), store.clone())
        .launch_machine(launch_request(operation('1'), instance.clone()))
        .expect("launch");
    let (hanging, gate) = backend.clone().with_execute_gate();
    let (store, running) = (store.clone(), instance.clone());
    let worker = thread::spawn(move || {
        Engine::with_state_store(hanging, store)
            .execute_machine(execute_request(operation('4'), running))
    });
    gate.wait_until_started();
    (instance, gate, worker)
}

/// A service lends its engines from a pool, and a stop that waited for a day-long command would
/// keep one for that day. A bounded engine answers within its bound, having touched nothing, and
/// the same stop sent again once the command has ended stops the machine.
#[test]
fn a_bounded_stop_gives_up_while_a_command_runs_and_succeeds_once_it_has_ended() {
    let (backend, calls) = TestBackend::new(Mode::Happy);
    let store = MemoryStateStore::new();
    let (instance, gate, worker) = running_a_command(&backend, &store);
    let mut engine = Engine::with_state_store(backend, store);
    engine.bound_termination_wait(Duration::from_millis(50));
    let stop = || StopMachineRequest::new(operation('5'), instance.clone());

    let started = Instant::now();
    let gave_up = engine.stop_machine(stop()).expect_err("the command runs");

    assert_eq!(
        gave_up,
        ManagedFailure::StateStore(StateStoreFailureKind::Conflict)
    );
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(
        !calls.lock().expect("call log").contains(&"cleanup"),
        "a stop that gave up released the machine under its command"
    );
    gate.release();
    worker.join().expect("worker joins").expect("the command");
    let stopped = engine.stop_machine(stop()).expect("the machine is free");
    assert_eq!(
        stopped.receipt().terminal_status(),
        &TerminalStatus::Stopped
    );
}

/// A host that keeps an Instance's checkpoints answers its destroy with a stop. That stop must
/// not wait for the command either: the machine is released under it and the record says stopped.
#[test]
fn a_stop_that_ends_commands_does_not_wait_for_one_and_records_a_stop() {
    let (backend, calls) = TestBackend::new(Mode::Happy);
    let store = MemoryStateStore::new();
    let (instance, gate, worker) = running_a_command(&backend, &store);
    // The command only returns, as it does on a real host, once its machine has been released.
    let (released, machine_gone) = (gate.clone(), calls.clone());
    let host = thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(10);
        let gone = || machine_gone.lock().expect("call log").contains(&"cleanup");
        while !gone() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        released.release();
        gone()
    });
    let mut engine = Engine::with_state_store(backend, store);

    let stopped = engine
        .stop_machine(StopMachineRequest::new(operation('5'), instance.clone()).ending_commands())
        .expect("the stop completes");

    assert!(
        host.join().expect("host joins"),
        "the stop waited for the command instead of releasing its machine"
    );
    assert_eq!(
        stopped.receipt().terminal_status(),
        &TerminalStatus::Stopped
    );
    worker
        .join()
        .expect("worker joins")
        .expect_err("the command's machine was released under it");
    let inspected = engine
        .inspect_machine(InspectMachineRequest::new(operation('7'), instance))
        .expect("a stopped Instance keeps its record");
    assert_eq!(inspected.state(), soma::MachineState::Stopped);
}

/// That stop stands in for a destroy, so its machine is released as a destroy's is. As a graceful
/// one it would wait minutes for the flush of a guest that never answers. The replay
/// decodes the durable record, so a receipt its own reader refuses would fail it.
#[test]
fn a_stop_that_ends_commands_releases_an_idle_machine_by_force() {
    let (backend, _) = TestBackend::new(Mode::Happy);
    let store = MemoryStateStore::new();
    let mut engine = Engine::with_state_store(backend, store);
    engine
        .launch_machine(launch_request(operation('1'), instance()))
        .expect("launch");
    let stop = || StopMachineRequest::new(operation('5'), instance()).ending_commands();

    let stopped = engine.stop_machine(stop()).expect("the stop completes");

    let receipt = stopped.receipt();
    assert_eq!(receipt.terminal_status(), &TerminalStatus::Stopped);
    assert_eq!(receipt.cleanup().method(), soma::CleanupMethod::Forced);
    assert_eq!(engine.stop_machine(stop()), Ok(stopped));
}

/// A destroy that finds a command's record asks the backend to release that command's machine.
/// A backend of another kind never held it, so it is not asked, and the record is left alone.
#[test]
fn a_destroy_through_another_backend_does_not_release_a_running_commands_machine() {
    let (backend, _) = TestBackend::new(Mode::Happy);
    let store = MemoryStateStore::new();
    let (instance, gate, worker) = running_a_command(&backend, &store);
    let (other, other_calls) = TestBackend::new(Mode::OtherBackend);
    let mut engine = Engine::with_state_store(other, store);

    let refused = engine
        .destroy_machine(DestroyMachineRequest::new(operation('6'), instance))
        .expect_err("the record names another backend");

    assert_eq!(
        refused,
        ManagedFailure::StateStore(StateStoreFailureKind::Corrupt)
    );
    assert!(other_calls.lock().expect("call log").is_empty());
    gate.release();
    worker.join().expect("worker joins").expect("the command");
}
