use soma::{
    DestroyMachineRequest, Engine, ManagedFailure, ManagedStateError, RunFailureKind,
    StopMachineRequest, TerminalStatus,
};

use crate::{
    fixtures::{
        COMMAND_END, FailingCasStore, execute_request, instance, launch_request, operation,
    },
    support::{Mode, TestBackend},
};

#[test]
fn interrupted_launch_is_rolled_back_before_exact_retry() {
    let (backend, calls) = TestBackend::new(Mode::Happy);
    let store = FailingCasStore::new([1]);
    let instance = instance();
    let request = launch_request(operation('1'), instance);
    let mut first = Engine::with_state_store(backend.clone(), store.clone());

    assert!(matches!(
        first.launch_machine(request.clone()),
        Err(ManagedFailure::Operation(_))
    ));
    drop(first);

    let mut restarted = Engine::with_state_store(backend, store);
    restarted
        .launch_machine(request)
        .expect("retry cleans the uncertain launch before relaunching");
    assert_eq!(
        *calls.lock().expect("call log poisoned"),
        ["resolve", "launch", "resolve", "cleanup", "launch"]
    );
}

#[test]
fn interrupted_execute_is_cleaned_and_never_run_twice() {
    let (backend, calls) = TestBackend::new(Mode::Happy);
    let store = FailingCasStore::new(COMMAND_END);
    let instance = instance();
    let mut first = Engine::with_state_store(backend.clone(), store.clone());
    first
        .launch_machine(launch_request(operation('1'), instance.clone()))
        .expect("launch");
    let execute = execute_request(operation('4'), instance.clone());
    assert!(matches!(
        first.execute_machine(execute.clone()),
        Err(ManagedFailure::Operation(_))
    ));
    drop(first);

    let mut restarted = Engine::with_state_store(backend.clone(), store.clone());
    assert!(matches!(
        restarted.execute_machine(execute.clone()),
        Err(ManagedFailure::Operation(_))
    ));
    assert!(matches!(
        restarted.execute_machine(execute),
        Err(ManagedFailure::ReplayUnavailable(_))
    ));
    assert_eq!(
        restarted
            .execute_machine(execute_request(operation('5'), instance))
            .expect_err("cleaned machine remains terminal"),
        ManagedFailure::State(ManagedStateError::MachineStopped)
    );
    assert_eq!(
        *calls.lock().expect("call log poisoned"),
        ["resolve", "launch", "execute", "cleanup"]
    );
}

/// A stop that finds a command its process abandoned reports the interruption once, and the
/// identical stop then succeeds: the command line and the MCP server both tell a caller to send
/// that stop again, which is true only while this holds.
#[test]
fn a_stop_that_finds_an_interrupted_command_succeeds_when_sent_again() {
    let (backend, calls) = TestBackend::new(Mode::Happy);
    let store = FailingCasStore::new(COMMAND_END);
    let instance = instance();
    let mut first = Engine::with_state_store(backend.clone(), store.clone());
    first
        .launch_machine(launch_request(operation('1'), instance.clone()))
        .expect("launch");
    assert!(
        first
            .execute_machine(execute_request(operation('4'), instance.clone()))
            .is_err(),
        "the command's outcome is never recorded"
    );
    drop(first);

    let stop = StopMachineRequest::new(operation('5'), instance);
    let mut restarted = Engine::with_state_store(backend, store);
    match restarted.stop_machine(stop.clone()) {
        Err(ManagedFailure::Operation(failure)) => {
            assert_eq!(failure.kind(), RunFailureKind::Interrupted);
        }
        other => panic!("the first stop reports the interrupted command, got {other:?}"),
    }
    let stopped = restarted
        .stop_machine(stop.clone())
        .expect("the identical stop finds the machine already cleaned up");
    assert_eq!(
        stopped.receipt().terminal_status(),
        &TerminalStatus::Stopped
    );
    assert_eq!(restarted.stop_machine(stop).expect("exact replay"), stopped);
    assert_eq!(
        *calls.lock().expect("call log poisoned"),
        ["resolve", "launch", "execute", "cleanup"]
    );
}

#[test]
fn interrupted_stop_resumes_cleanup_and_then_replays_exactly() {
    let (backend, calls) = TestBackend::new(Mode::Happy);
    let store = FailingCasStore::new([3]);
    let instance = instance();
    let stop = StopMachineRequest::new(operation('5'), instance.clone());
    let mut first = Engine::with_state_store(backend.clone(), store.clone());
    first
        .launch_machine(launch_request(operation('1'), instance))
        .expect("launch");
    assert!(matches!(
        first.stop_machine(stop.clone()),
        Err(ManagedFailure::Operation(_))
    ));
    drop(first);

    let mut restarted = Engine::with_state_store(backend.clone(), store.clone());
    let completed = restarted
        .stop_machine(stop.clone())
        .expect("cleanup resumes");
    drop(restarted);
    let mut replay = Engine::with_state_store(backend, store);
    assert_eq!(completed, replay.stop_machine(stop).expect("exact replay"));
    assert_eq!(
        *calls.lock().expect("call log poisoned"),
        ["resolve", "launch", "cleanup", "cleanup"]
    );
}

/// The caller that began a termination is gone, and nobody else knows its operation id.
#[test]
fn an_interrupted_termination_is_finished_by_another_operation() {
    for (interrupted_destroy, digit) in [(false, '6'), (true, '7')] {
        let (backend, calls) = TestBackend::new(Mode::Happy);
        let store = FailingCasStore::new([3]);
        let instance = instance();
        let mut first = Engine::with_state_store(backend.clone(), store.clone());
        first
            .launch_machine(launch_request(operation('1'), instance.clone()))
            .expect("launch");
        let stop = StopMachineRequest::new(operation('5'), instance.clone());
        let destroy = DestroyMachineRequest::new(operation('5'), instance.clone());
        if interrupted_destroy {
            assert!(first.destroy_machine(destroy).is_err());
        } else {
            assert!(first.stop_machine(stop).is_err());
        }
        drop(first);

        let mut restarted = Engine::with_state_store(backend, store);
        if interrupted_destroy {
            assert_eq!(
                restarted
                    .stop_machine(StopMachineRequest::new(operation('8'), instance.clone()))
                    .expect_err("a sandbox being destroyed never becomes a stopped one"),
                ManagedFailure::State(ManagedStateError::OperationConflict)
            );
        }
        let destroyed = restarted
            .destroy_machine(DestroyMachineRequest::new(operation(digit), instance))
            .expect("the cleanup is run again and finished");
        assert_eq!(
            destroyed.receipt().terminal_status(),
            &TerminalStatus::Destroyed
        );
        assert_eq!(
            *calls.lock().expect("call log poisoned"),
            ["resolve", "launch", "cleanup", "cleanup"]
        );
    }
}

#[test]
fn replacement_broker_waits_for_publication_and_only_restores_the_authorized_capture() {
    use soma::{GenerationId, MachineName, StateStoreFailureKind};

    let (backend, calls) = TestBackend::new(Mode::Happy);
    let store = FailingCasStore::new([1]);
    let instance = instance();
    let owner = MachineName::parse("tenant-a").expect("owner");
    let other = MachineName::parse("tenant-b").expect("other owner");
    let generation = GenerationId::new(format!("sha256:{}", "3".repeat(64))).expect("generation");
    let digest = GenerationId::new(format!("sha256:{}", "4".repeat(64))).expect("receipt");
    let checkpoint = operation('a');
    let restore = launch_request(operation('b'), instance.clone()).with_name(owner.clone());
    let mut first = Engine::with_state_store(backend.clone(), store.clone());

    let install = |engine: &mut Engine<_, _>| {
        engine.install_recovery_source(&instance, &owner, &checkpoint, &generation, &digest, || {
            Ok::<_, ()>(())
        })
    };
    assert_eq!(
        install(&mut first),
        Err(ManagedFailure::StateStore(
            StateStoreFailureKind::Unavailable
        ))
    );
    assert_eq!(first.restore_owner(&instance).expect("owner"), None);
    assert!(first.list_machines().expect("census").is_empty());
    assert_eq!(
        first.launch_machine(restore.clone()).expect_err("reserved"),
        ManagedFailure::State(ManagedStateError::OperationConflict)
    );
    assert_eq!(
        first
            .restore_machine(restore.clone(), &checkpoint)
            .expect_err("unconfirmed"),
        ManagedFailure::State(ManagedStateError::OperationConflict),
    );
    drop(first);

    let mut restarted = Engine::with_state_store(backend, store);
    assert_eq!(
        restarted.install_recovery_source(
            &instance,
            &other,
            &checkpoint,
            &generation,
            &digest,
            || -> Result<(), ()> {
                panic!("wrong owner must not publish");
            }
        ),
        Err(ManagedFailure::State(ManagedStateError::OperationConflict)),
    );
    assert_eq!(install(&mut restarted), Ok(Ok(())));
    assert_eq!(install(&mut restarted), Ok(Ok(())));
    assert_eq!(
        restarted.restore_owner(&instance).expect("owner"),
        Some(owner)
    );

    assert!(
        !restarted
            .permits_checkpoint_transfer(&instance, &checkpoint, &generation, &generation)
            .expect("binding")
    );
    assert_eq!(
        restarted
            .restore_machine(restore.clone(), &operation('c'))
            .expect_err("wrong checkpoint"),
        ManagedFailure::State(ManagedStateError::OperationConflict),
    );
    assert_eq!(
        restarted
            .restore_machine(restore.clone().with_name(other), &checkpoint)
            .expect_err("wrong owner"),
        ManagedFailure::State(ManagedStateError::OperationConflict),
    );

    let ready = restarted
        .restore_machine(restore.clone(), &checkpoint)
        .expect("restore");
    assert_eq!(
        restarted
            .restore_machine(restore, &checkpoint)
            .expect("replay"),
        ready
    );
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
