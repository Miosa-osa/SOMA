use std::thread;

use soma::{
    Capabilities, DestroyMachineRequest, Engine, InstanceId, LaunchMachineRequest, MachineName,
    MachineShape, ManagedFailure, ManagedStateError, MemoryStateStore, OciImage, OperationId,
    StopMachineRequest,
};

use crate::{
    fixtures::{execute_request, instance, launch_request, operation},
    support::{Mode, TestBackend},
};

/// The fixture launch, with the network a platform sandbox runs with.
fn networked(operation_id: OperationId, instance_id: InstanceId) -> LaunchMachineRequest {
    LaunchMachineRequest::new(
        operation_id,
        instance_id,
        OciImage::parse("node:22").expect("image"),
        MachineShape::new(1, 1_024, 8_192)
            .expect("shape")
            .with_capabilities(Capabilities::unspecified().with_network_access()),
    )
}

fn child() -> InstanceId {
    InstanceId::new("33333333333333333333333333333333").expect("child")
}

#[test]
fn a_fork_of_a_networked_sandbox_keeps_its_network() {
    let (backend, calls) = TestBackend::new(Mode::Happy);
    let mut engine = Engine::with_state_store(backend, MemoryStateStore::new());
    let owner = MachineName::parse("tenant-a").expect("owner");
    let source = networked(operation('1'), instance()).with_name(owner.clone());
    engine
        .launch_machine(source.clone())
        .expect("launch source");

    let fork = networked(operation('2'), child()).with_name(owner);
    engine
        .fork_machine(fork, &instance(), &operation('a'))
        .expect("a fork asks for the same network its source runs with");

    assert_eq!(
        calls
            .lock()
            .expect("call log")
            .iter()
            .filter(|call| **call == "launch_checkpoint")
            .count(),
        1,
    );
}

#[test]
fn a_fork_still_refuses_a_shape_its_source_does_not_run() {
    let (backend, _) = TestBackend::new(Mode::Happy);
    let mut engine = Engine::with_state_store(backend, MemoryStateStore::new());
    let owner = MachineName::parse("tenant-a").expect("owner");
    let source = networked(operation('1'), instance()).with_name(owner.clone());
    engine.launch_machine(source).expect("launch source");

    let isolated = launch_request(operation('2'), child()).with_name(owner);
    assert_eq!(
        engine
            .fork_machine(isolated, &instance(), &operation('a'))
            .expect_err("the fork's shape differs from its source"),
        ManagedFailure::State(ManagedStateError::OperationConflict),
    );
}

#[test]
fn an_unnamed_http_source_can_fork_into_a_named_child() {
    let (backend, calls) = TestBackend::new(Mode::Happy);
    let mut engine = Engine::with_state_store(backend, MemoryStateStore::new());
    let source = networked(operation('1'), instance());
    engine
        .launch_machine(source)
        .expect("launch unnamed source");

    let owner = MachineName::parse("tenant-a").expect("owner");
    let fork = networked(operation('2'), child()).with_name(owner);
    engine
        .fork_machine(fork, &instance(), &operation('a'))
        .expect("an unnamed HTTP-created source forks into a named child");

    assert_eq!(
        calls
            .lock()
            .expect("call log")
            .iter()
            .filter(|call| **call == "launch_checkpoint")
            .count(),
        1,
    );
}

#[test]
fn a_named_source_refuses_a_fork_for_a_different_owner() {
    let (backend, _) = TestBackend::new(Mode::Happy);
    let mut engine = Engine::with_state_store(backend, MemoryStateStore::new());
    let owner_a = MachineName::parse("tenant-a").expect("owner a");
    let owner_b = MachineName::parse("tenant-b").expect("owner b");
    let source = networked(operation('1'), instance()).with_name(owner_a);
    engine.launch_machine(source).expect("launch named source");

    let fork = networked(operation('2'), child()).with_name(owner_b);
    assert_eq!(
        engine
            .fork_machine(fork, &instance(), &operation('a'))
            .expect_err("a named source refuses a fork for another owner"),
        ManagedFailure::State(ManagedStateError::MachineNotFound),
    );
}

#[test]
fn a_fork_succeeds_while_the_source_is_stopping() {
    let (backend, calls) = TestBackend::new(Mode::Happy);
    let (backend, gate) = backend.with_cleanup_gate();
    let store = MemoryStateStore::new();
    let owner = MachineName::parse("tenant-a").expect("owner");
    let source_id = instance();
    let mut launcher = Engine::with_state_store(backend.clone(), store.clone());
    launcher
        .launch_machine(networked(operation('1'), source_id.clone()).with_name(owner.clone()))
        .expect("launch source");

    let stop_backend = backend.clone();
    let stop_store = store.clone();
    let stop_id = source_id.clone();
    let stopper = thread::spawn(move || {
        Engine::with_state_store(stop_backend, stop_store)
            .stop_machine(StopMachineRequest::new(operation('5'), stop_id))
    });
    gate.wait_until_started();

    let mut forker = Engine::with_state_store(backend, store);
    let fork = networked(operation('2'), child()).with_name(owner.clone());
    forker
        .fork_machine(fork, &source_id, &operation('a'))
        .expect("a published checkpoint forks cleanly while its source is stopping");
    assert_eq!(
        forker.restore_owner(&source_id).expect("restore owner"),
        Some(owner),
        "a stopping source still belongs to its recorded owner",
    );

    gate.release();
    stopper
        .join()
        .expect("stopper joins")
        .expect("stop completes");
    assert_eq!(
        calls
            .lock()
            .expect("call log")
            .iter()
            .filter(|call| **call == "launch_checkpoint")
            .count(),
        1,
    );
}

#[test]
fn a_fork_is_refused_while_the_source_is_destroying() {
    let (backend, _) = TestBackend::new(Mode::Happy);
    let (backend, gate) = backend.with_cleanup_gate();
    let store = MemoryStateStore::new();
    let owner = MachineName::parse("tenant-a").expect("owner");
    let source_id = instance();
    let mut launcher = Engine::with_state_store(backend.clone(), store.clone());
    launcher
        .launch_machine(networked(operation('1'), source_id.clone()).with_name(owner.clone()))
        .expect("launch source");

    let destroy_backend = backend.clone();
    let destroy_store = store.clone();
    let destroy_id = source_id.clone();
    let destroyer = thread::spawn(move || {
        Engine::with_state_store(destroy_backend, destroy_store)
            .destroy_machine(DestroyMachineRequest::new(operation('5'), destroy_id))
    });
    gate.wait_until_started();

    let mut forker = Engine::with_state_store(backend, store);
    assert_eq!(
        forker.restore_owner(&source_id).expect("restore owner"),
        None,
        "a destroying source discards its checkpoints and reports no restore owner",
    );
    let fork = networked(operation('2'), child()).with_name(owner);
    assert_eq!(
        forker
            .fork_machine(fork, &source_id, &operation('a'))
            .expect_err("a destroying source refuses forks"),
        ManagedFailure::State(ManagedStateError::MachineNotFound),
    );

    gate.release();
    destroyer
        .join()
        .expect("destroyer joins")
        .expect("destroy completes");
}

#[test]
fn restore_owner_and_fork_succeed_while_the_source_is_executing() {
    let (backend, calls) = TestBackend::new(Mode::Happy);
    let (backend, gate) = backend.with_execute_gate();
    let store = MemoryStateStore::new();
    let owner = MachineName::parse("tenant-a").expect("owner");
    let source_id = instance();
    let mut launcher = Engine::with_state_store(backend.clone(), store.clone());
    launcher
        .launch_machine(networked(operation('1'), source_id.clone()).with_name(owner.clone()))
        .expect("launch source");

    let exec_backend = backend.clone();
    let exec_store = store.clone();
    let exec_id = source_id.clone();
    let runner = thread::spawn(move || {
        Engine::with_state_store(exec_backend, exec_store)
            .execute_machine(execute_request(operation('4'), exec_id))
    });
    gate.wait_until_started();

    let mut forker = Engine::with_state_store(backend, store);
    assert_eq!(
        forker.restore_owner(&source_id).expect("restore owner"),
        Some(owner.clone()),
        "an executing source still reports its recorded owner",
    );
    let fork = networked(operation('2'), child()).with_name(owner);
    forker
        .fork_machine(fork, &source_id, &operation('a'))
        .expect("a fork succeeds while its source is running a command");

    gate.release();
    runner
        .join()
        .expect("runner joins")
        .expect("execute completes");
    assert_eq!(
        calls
            .lock()
            .expect("call log")
            .iter()
            .filter(|call| **call == "launch_checkpoint")
            .count(),
        1,
    );
}
