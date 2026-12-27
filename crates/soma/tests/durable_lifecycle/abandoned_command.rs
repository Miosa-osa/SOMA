//! A command whose process died, on a machine that outlived that process (ADR 0117).

use soma::{
    BackendFailureKind, DestroyMachineRequest, Engine, FileMachineRequest, FileOperation,
    ManagedFailure, StopMachineRequest, TerminalStatus,
};

use crate::{
    fixtures::{
        COMMAND_END, FailingCasStore, execute_request, instance, launch_request, operation,
    },
    support::{Mode, TestBackend},
};

type Calls = std::sync::Arc<std::sync::Mutex<Vec<&'static str>>>;

/// A restarted engine over a machine whose first command, operation 4, was never recorded as over.
fn restarted(mode: Mode) -> (Engine<TestBackend, FailingCasStore>, Calls) {
    let (backend, calls) = TestBackend::new(mode);
    let store = FailingCasStore::new(COMMAND_END);
    let mut first = Engine::with_state_store(backend.clone(), store.clone());
    first
        .launch_machine(launch_request(operation('1'), instance()))
        .expect("launch");
    assert!(
        first
            .execute_machine(execute_request(operation('4'), instance()))
            .is_err()
    );
    drop(first);
    (Engine::with_state_store(backend, store), calls)
}

fn called(calls: &Calls, name: &str) -> usize {
    let calls = calls.lock().expect("call log poisoned");
    calls.iter().filter(|call| **call == name).count()
}

#[test]
fn a_machine_that_proves_the_command_over_is_kept_and_the_command_never_runs_twice() {
    let (mut engine, calls) = restarted(Mode::CommandOver);

    let next = engine.execute_machine(execute_request(operation('5'), instance()));
    assert!(next.is_ok(), "the next command runs: {next:?}");
    let repeated = engine.execute_machine(execute_request(operation('4'), instance()));
    assert!(
        matches!(repeated, Err(ManagedFailure::ReplayUnavailable(_))),
        "the abandoned command is not run again: {repeated:?}"
    );

    assert_eq!(called(&calls, "execute"), 2);
    assert_eq!(called(&calls, "cleanup"), 0);
}

#[test]
fn a_file_operation_is_served_after_an_abandoned_command() {
    let (mut engine, calls) = restarted(Mode::CommandOver);
    let read = FileMachineRequest::new(
        operation('6'),
        instance(),
        FileOperation::Stat {
            path: b"/etc/hosts".to_vec(),
        },
    );

    assert!(engine.file_machine(read).is_ok());
    assert_eq!(called(&calls, "cleanup"), 0);
}

#[test]
fn a_command_that_still_runs_is_waited_for_and_costs_nothing() {
    let (mut engine, calls) = restarted(Mode::CommandStillRunning);
    let busy = ManagedFailure::Backend(BackendFailureKind::MachineBusy);

    for digit in ['5', '6'] {
        assert_eq!(
            engine
                .execute_machine(execute_request(operation(digit), instance()))
                .expect_err("the abandoned command holds the machine"),
            busy
        );
    }
    let stop = StopMachineRequest::new(operation('7'), instance());
    assert_eq!(engine.stop_machine(stop).expect_err("a stop waits"), busy);
    assert_eq!(called(&calls, "cleanup"), 0);

    let destroyed = engine
        .destroy_machine(DestroyMachineRequest::new(operation('8'), instance()))
        .or_else(|_| engine.destroy_machine(DestroyMachineRequest::new(operation('8'), instance())))
        .expect("a destroy ends it all the same");
    assert_eq!(
        destroyed.receipt().terminal_status(),
        &TerminalStatus::Destroyed
    );
}

#[test]
fn a_stop_after_an_abandoned_command_is_an_ordinary_stop() {
    let (mut engine, _calls) = restarted(Mode::CommandOver);
    let stopped = engine
        .stop_machine(StopMachineRequest::new(operation('7'), instance()))
        .expect("the first stop already succeeds");
    assert_eq!(
        stopped.receipt().terminal_status(),
        &TerminalStatus::Stopped
    );
}
