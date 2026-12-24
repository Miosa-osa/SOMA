use std::{thread, time::Duration};

use soma::{
    Engine, FileMachineRequest, FileOperation, InspectMachineRequest, InstanceId, ManagedFailure,
    MemoryStateStore, StopMachineRequest,
};

use crate::{
    fixtures::{command_ended, execute_request, instance, launch_request, operation},
    support::{Mode, TestBackend},
};

/// Agents run several commands at once on one sandbox. A second command waits its turn rather
/// than finding the first one's Executing record and taking it for a crash (SOMA#243).
#[test]
fn a_second_command_waits_for_the_running_one_and_both_succeed() {
    let (backend, calls) = TestBackend::new(Mode::Happy);
    let (backend, gate) = backend.with_execute_gate();
    let store = MemoryStateStore::new();
    let instance = instance();
    let mut launcher = Engine::with_state_store(backend.clone(), store.clone());
    launcher
        .launch_machine(launch_request(operation('1'), instance.clone()))
        .expect("launch");
    let worker = spawn_execute(&backend, &store, &instance, '4');
    gate.wait_until_started();

    let contender = spawn_execute(&backend, &store, &instance, '5');
    let file = {
        let (backend, store, instance) = (backend.clone(), store.clone(), instance.clone());
        thread::spawn(move || {
            Engine::with_state_store(backend, store).file_machine(FileMachineRequest::new(
                operation('6'),
                instance,
                FileOperation::Read {
                    path: b"/etc/hostname".to_vec(),
                },
            ))
        })
    };
    thread::sleep(Duration::from_millis(300));
    assert!(
        !contender.is_finished() && !file.is_finished(),
        "an operation on a machine running a command must wait for it, not answer at once"
    );
    gate.release();
    worker.join().expect("worker joins").expect("first command");
    contender
        .join()
        .expect("contender joins")
        .expect("second command");
    file.join().expect("file joins").expect("file operation");
    let calls = calls.lock().expect("call log poisoned").clone();
    assert!(
        !calls.contains(&"cleanup"),
        "the machine was released: {calls:?}"
    );
    assert_eq!(calls.iter().filter(|call| **call == "execute").count(), 2);
}

fn spawn_execute(
    backend: &TestBackend,
    store: &MemoryStateStore,
    instance: &InstanceId,
    digit: char,
) -> thread::JoinHandle<Result<soma::MachineExecution, ManagedFailure>> {
    let (backend, store, instance) = (backend.clone(), store.clone(), instance.clone());
    thread::spawn(move || {
        Engine::with_state_store(backend, store)
            .execute_machine(execute_request(operation(digit), instance))
    })
}

/// A stop sent while a command runs is a stop, not the recovery of a crashed command: the command
/// finishes, and then the machine is stopped gracefully under the stop's own receipt.
#[test]
fn a_stop_waits_for_the_running_command_and_an_inspection_does_not() {
    let (backend, calls) = TestBackend::new(Mode::Happy);
    let (backend, gate) = backend.with_execute_gate();
    let store = MemoryStateStore::new();
    let instance = instance();
    let mut engine = Engine::with_state_store(backend.clone(), store.clone());
    engine
        .launch_machine(launch_request(operation('1'), instance.clone()))
        .expect("launch");
    let worker = spawn_execute(&backend, &store, &instance, '4');
    gate.wait_until_started();

    let inspected = engine
        .inspect_machine(InspectMachineRequest::new(operation('6'), instance.clone()))
        .expect("a sandbox running a command is healthy");
    assert_eq!(inspected.state(), soma::MachineState::Ready);
    assert!(!inspected.machine_lost());
    inspected.receipt().validate().expect("valid receipt");

    let stopper = spawn_stop(&backend, &store, &instance, '5');
    thread::sleep(Duration::from_millis(300));
    assert!(
        !stopper.is_finished(),
        "the command still holds the machine"
    );
    gate.release();

    worker.join().expect("worker joins").expect("command");
    let ended = stopper.join().expect("stopper joins").expect("stop");
    assert_eq!(
        ended.receipt().terminal_status(),
        &soma::TerminalStatus::Stopped
    );
    assert_eq!(
        *calls.lock().expect("call log poisoned"),
        ["resolve", "launch", "execute", "liveness", "cleanup"]
    );
}

/// A command may be allowed a day, and a hung one uses all of it. A destroy ends the machine under
/// it instead of waiting for the turn the command holds.
#[test]
fn a_destroy_does_not_wait_for_a_command_that_never_returns() {
    let (backend, calls) = TestBackend::new(Mode::Happy);
    let (hanging, gate) = backend.clone().with_execute_gate();
    let store = MemoryStateStore::new();
    let instance = instance();
    let mut engine = Engine::with_state_store(backend, store.clone());
    engine
        .launch_machine(launch_request(operation('1'), instance.clone()))
        .expect("launch");
    let worker = spawn_execute(&hanging, &store, &instance, '4');
    gate.wait_until_started();

    // The command only returns, as it does on a real host, once its machine has been released.
    let released = gate.clone();
    let (machine_gone, recorded) = (calls.clone(), store.clone());
    let host = thread::spawn(move || {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while std::time::Instant::now() < deadline {
            if machine_gone
                .lock()
                .expect("call log poisoned")
                .contains(&"cleanup")
                && command_ended(&recorded)
            {
                released.release();
                return true;
            }
            thread::sleep(Duration::from_millis(5));
        }
        released.release();
        false
    });
    let destroyed = engine
        .destroy_machine(soma::DestroyMachineRequest::new(
            operation('6'),
            instance.clone(),
        ))
        .expect("the destroy completes");
    assert!(
        host.join().expect("host joins"),
        "the destroy waited for the command instead of releasing its machine"
    );
    assert_eq!(
        destroyed.receipt().terminal_status(),
        &soma::TerminalStatus::Destroyed
    );
    worker
        .join()
        .expect("worker joins")
        .expect_err("the command's machine was destroyed under it");
    assert_eq!(
        engine
            .inspect_machine(InspectMachineRequest::new(operation('7'), instance))
            .expect_err("the ended command does not bring the record back"),
        ManagedFailure::State(soma::ManagedStateError::MachineNotFound)
    );
}

#[test]
fn a_destroy_waits_for_a_running_stop_and_cleans_nothing_twice() {
    let (backend, calls) = TestBackend::new(Mode::Happy);
    let (backend, gate) = backend.with_cleanup_gate();
    let store = MemoryStateStore::new();
    let instance = instance();
    let mut engine = Engine::with_state_store(backend.clone(), store.clone());
    engine
        .launch_machine(launch_request(operation('1'), instance.clone()))
        .expect("launch");
    let stopper = spawn_stop(&backend, &store, &instance, '5');
    gate.wait_until_started();

    let destroyer = thread::spawn(move || {
        engine.destroy_machine(soma::DestroyMachineRequest::new(operation('6'), instance))
    });
    thread::sleep(Duration::from_millis(300));
    assert!(
        !destroyer.is_finished(),
        "the stop is still releasing the machine"
    );
    gate.release();
    stopper
        .join()
        .expect("stopper joins")
        .expect("stop completes");
    destroyer
        .join()
        .expect("destroyer joins")
        .expect("the stopped machine is let go of");
    assert_eq!(
        *calls.lock().expect("call log poisoned"),
        ["resolve", "launch", "cleanup"]
    );
}

fn spawn_stop(
    backend: &TestBackend,
    store: &MemoryStateStore,
    instance: &InstanceId,
    digit: char,
) -> thread::JoinHandle<Result<soma::MachineStop, ManagedFailure>> {
    let (backend, store, instance) = (backend.clone(), store.clone(), instance.clone());
    thread::spawn(move || {
        Engine::with_state_store(backend, store)
            .stop_machine(StopMachineRequest::new(operation(digit), instance))
    })
}
