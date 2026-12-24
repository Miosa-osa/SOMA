//! A machine whose worker died, a launch its host restarted under, and a failed launch can all be
//! let go of and created again under the same identity (SOMA#220).

use soma::{Engine, ManagedFailure, ManagedStateError, StopMachineRequest};

use crate::{
    fixtures::{
        COMMAND_END, FailingCasStore, execute_request, instance, launch_request, operation,
    },
    support::{Mode, TestBackend},
};

/// SOMA#220: a launch left launching (its host restarted under it) can be destroyed, and the
/// identity can then be created again.
#[test]
fn a_launch_left_launching_can_be_destroyed_and_created_again() {
    let (backend, calls) = TestBackend::new(Mode::Happy);
    let store = FailingCasStore::new([1]);
    let mut first = Engine::with_state_store(backend.clone(), store.clone());
    assert!(
        first
            .launch_machine(launch_request(operation('1'), instance()))
            .is_err()
    );
    drop(first);

    let mut restarted = Engine::with_state_store(backend, store);
    let destroyed = restarted
        .destroy_machine(soma::DestroyMachineRequest::new(operation('2'), instance()))
        .expect("the stuck launch is rolled back and destroyed");
    assert_eq!(
        destroyed.receipt().terminal_status(),
        &soma::TerminalStatus::Destroyed
    );
    assert!(
        calls.lock().expect("call log").contains(&"cleanup"),
        "the half-built machine was released"
    );
    let replay = restarted
        .destroy_machine(soma::DestroyMachineRequest::new(operation('2'), instance()))
        .expect("the same destroy replays");
    assert_eq!(replay.receipt(), destroyed.receipt());
    restarted
        .launch_machine(launch_request(operation('3'), instance()))
        .expect("the identity is free again");
}

/// SOMA#220: a create that the backend refused leaves a record that a destroy now releases.
#[test]
fn a_failed_launch_can_be_destroyed() {
    let (backend, _) = TestBackend::new(Mode::LaunchFailure);
    let mut engine = Engine::with_state_store(backend, soma::MemoryStateStore::new());
    assert!(
        engine
            .launch_machine(launch_request(operation('1'), instance()))
            .is_err()
    );
    engine
        .destroy_machine(soma::DestroyMachineRequest::new(operation('2'), instance()))
        .expect("a failed launch's record is destroyed");
}

/// SOMA#220: the worker of a running machine died; a create of the same identity boots it again.
#[test]
fn a_crashed_machine_is_booted_again_by_a_create_of_its_identity() {
    let store = soma::MemoryStateStore::new();
    let (live, _) = TestBackend::new(Mode::Happy);
    Engine::with_state_store(live, store.clone())
        .launch_machine(launch_request(operation('1'), instance()))
        .expect("launch");

    let (crashed, calls) = TestBackend::new(Mode::Crashed);
    let mut engine = Engine::with_state_store(crashed, store);
    engine
        .launch_machine(launch_request(operation('2'), instance()))
        .expect("a machine reported gone is booted again under its identity");
    let log = calls.lock().expect("call log").clone();
    let cleanup = log.iter().position(|call| *call == "cleanup");
    let launch = log.iter().rposition(|call| *call == "launch");
    assert!(
        cleanup < launch,
        "what was left is released before the new boot: {log:?}"
    );
}

/// The machine and the process running its command died together, which left the record executing.
/// Inspection said stopped and lost, and every create was refused as a conflict.
#[test]
fn a_machine_lost_during_a_command_is_booted_again_by_a_create_of_its_identity() {
    // The launch publishes, the command starts, and its end is never written.
    let store = FailingCasStore::new(COMMAND_END);
    let (live, _) = TestBackend::new(Mode::Happy);
    let mut first = Engine::with_state_store(live.clone(), store.clone());
    first
        .launch_machine(launch_request(operation('1'), instance()))
        .expect("launch");
    first
        .execute_machine(execute_request(operation('2'), instance()))
        .expect_err("the end of the command is not recorded");
    drop(first);

    assert_eq!(
        Engine::with_state_store(live, store.clone())
            .launch_machine(launch_request(operation('3'), instance()))
            .expect_err("a machine that is up keeps its identity"),
        ManagedFailure::State(ManagedStateError::OperationConflict)
    );
    let (crashed, calls) = TestBackend::new(Mode::Crashed);
    Engine::with_state_store(crashed, store)
        .launch_machine(launch_request(operation('3'), instance()))
        .expect("a machine reported gone is booted again under its identity");
    let log = calls.lock().expect("call log").clone();
    assert!(
        log.iter().position(|call| *call == "cleanup")
            < log.iter().position(|call| *call == "launch"),
        "what was left is released before the new boot: {log:?}"
    );
}

/// A machine the backend reports live keeps its identity: a second create is refused.
#[test]
fn a_live_machine_is_never_replaced_by_a_create_of_its_identity() {
    let (backend, _) = TestBackend::new(Mode::Happy);
    let mut engine = Engine::with_state_store(backend, soma::MemoryStateStore::new());
    engine
        .launch_machine(launch_request(operation('1'), instance()))
        .expect("launch");
    assert!(matches!(
        engine.launch_machine(launch_request(operation('2'), instance())),
        Err(ManagedFailure::State(
            ManagedStateError::MachineAlreadyExists
        ))
    ));
}

/// SOMA#220: a stop of a stopped machine answers with the stop that stopped it.
#[test]
fn a_second_stop_answers_like_the_first() {
    let (backend, _) = TestBackend::new(Mode::Happy);
    let mut engine = Engine::with_state_store(backend, soma::MemoryStateStore::new());
    engine
        .launch_machine(launch_request(operation('1'), instance()))
        .expect("launch");
    let first = engine
        .stop_machine(StopMachineRequest::new(operation('2'), instance()))
        .expect("stop");
    let second = engine
        .stop_machine(StopMachineRequest::new(operation('3'), instance()))
        .expect("a second stop is not a conflict");
    assert_eq!(first.receipt(), second.receipt());
}

/// SOMA#220: a running machine whose worker died reads as stopped, and the read changes nothing,
/// so the platform restarts it and the restart's create releases the record.
#[test]
fn a_crashed_machine_reads_as_stopped_and_the_read_writes_nothing() {
    use soma::StateStore as _;
    let mut store = soma::MemoryStateStore::new();
    let (live, _) = TestBackend::new(Mode::Happy);
    Engine::with_state_store(live, store.clone())
        .launch_machine(launch_request(operation('1'), instance()))
        .expect("launch");
    let before = store.load(&instance()).expect("load");

    let (crashed, _) = TestBackend::new(Mode::Crashed);
    let mut engine = Engine::with_state_store(crashed, store.clone());
    let inspection = engine
        .inspect_machine(soma::InspectMachineRequest::new(operation('2'), instance()))
        .expect("a lost machine is answered, not failed");
    assert_eq!(format!("{:?}", inspection.state()), "Stopped");
    assert_eq!(
        store.load(&instance()).expect("load"),
        before,
        "the read wrote nothing"
    );
}

/// A create the backend refused never made a sandbox, so reading it answers that there is none
/// rather than a conflict, while its record still replays an exact repeat.
#[test]
fn a_failed_launch_reads_as_no_sandbox() {
    let (backend, _) = TestBackend::new(Mode::LaunchFailure);
    let mut engine = Engine::with_state_store(backend, soma::MemoryStateStore::new());
    assert!(
        engine
            .launch_machine(launch_request(operation('1'), instance()))
            .is_err()
    );
    assert_eq!(
        engine
            .inspect_machine(soma::InspectMachineRequest::new(operation('2'), instance()))
            .expect_err("no sandbox"),
        ManagedFailure::State(ManagedStateError::MachineNotFound)
    );
}

/// A destroyed sandbox is gone, so reading it answers that there is none rather than a conflict.
#[test]
fn a_destroyed_sandbox_reads_as_no_sandbox() {
    let (backend, _) = TestBackend::new(Mode::Happy);
    let mut engine = Engine::with_state_store(backend, soma::MemoryStateStore::new());
    engine
        .launch_machine(launch_request(operation('1'), instance()))
        .expect("launch");
    engine
        .destroy_machine(soma::DestroyMachineRequest::new(operation('2'), instance()))
        .expect("destroy");
    assert_eq!(
        engine
            .inspect_machine(soma::InspectMachineRequest::new(operation('3'), instance()))
            .expect_err("no sandbox"),
        ManagedFailure::State(ManagedStateError::MachineNotFound)
    );
}

/// A stop recorded over a destroy would read as a sandbox that can be started again.
#[test]
fn a_stop_of_a_destroyed_sandbox_finds_none_and_leaves_the_destroy_recorded() {
    let (backend, _) = TestBackend::new(Mode::Happy);
    let mut engine = Engine::with_state_store(backend, soma::MemoryStateStore::new());
    engine
        .launch_machine(launch_request(operation('1'), instance()))
        .expect("launch");
    let destroy = soma::DestroyMachineRequest::new(operation('2'), instance());
    let destroyed = engine.destroy_machine(destroy.clone()).expect("destroy");
    assert_eq!(
        engine
            .stop_machine(StopMachineRequest::new(operation('3'), instance()))
            .expect_err("no sandbox"),
        ManagedFailure::State(ManagedStateError::MachineNotFound)
    );
    assert_eq!(
        engine
            .destroy_machine(destroy)
            .expect("the destroy replays"),
        destroyed
    );
}

/// The platform reads a stopped sandbox's state to show it and to start it again, so a stopped
/// sandbox reads as stopped rather than as a conflict.
#[test]
fn a_stopped_sandbox_reads_as_stopped() {
    let (backend, _) = TestBackend::new(Mode::Happy);
    let mut engine = Engine::with_state_store(backend, soma::MemoryStateStore::new());
    engine
        .launch_machine(launch_request(operation('1'), instance()))
        .expect("launch");
    engine
        .stop_machine(StopMachineRequest::new(operation('2'), instance()))
        .expect("stop");
    let inspection = engine
        .inspect_machine(soma::InspectMachineRequest::new(operation('3'), instance()))
        .expect("a stopped sandbox is read");
    assert_eq!(inspection.state(), soma::MachineState::Stopped);
    assert!(!inspection.machine_lost(), "a stop is not a lost machine");
}

#[test]
fn a_vanished_host_is_reported_absent_in_list_and_stopped_machine_lost_in_inspect() {
    let store = soma::MemoryStateStore::new();
    let (live, _) = TestBackend::new(Mode::Happy);
    Engine::with_state_store(live, store.clone())
        .launch_machine(launch_request(operation('1'), instance()))
        .expect("launch");

    let (crashed, _) = TestBackend::new(Mode::Crashed);
    let mut engine = Engine::with_state_store(crashed, store);

    let entries = engine.list_machines().expect("list succeeds");
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].liveness(), soma::SandboxLiveness::Absent);

    let inspection = engine
        .inspect_machine(soma::InspectMachineRequest::new(operation('2'), instance()))
        .expect("inspect reports stopped instead of ready or failure");
    assert_eq!(inspection.state(), soma::MachineState::Stopped);
    assert!(inspection.machine_lost());
}
