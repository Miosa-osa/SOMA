use soma::{
    Engine, InspectMachineRequest, ManagedFailure, MemoryStateStore, OperationId, StateRecord,
    StateStoreFailureKind, StopMachineRequest,
};

use crate::{
    fixtures::{
        FailingCasStore, StaticStore, execute_request, instance, launch_request, operation,
        valid_active_record,
    },
    support::{Mode, TestBackend},
};

#[test]
fn managed_state_survives_engine_restarts_and_replays_without_side_effects() {
    let (backend, calls) = TestBackend::new(Mode::Happy);
    let store = MemoryStateStore::new();
    let instance = instance();
    let mut launch_engine = Engine::with_state_store(backend.clone(), store.clone());
    launch_engine
        .launch_machine(launch_request(operation('1'), instance.clone()))
        .expect("launch");
    drop(launch_engine);

    let mut command_engine = Engine::with_state_store(backend.clone(), store.clone());
    command_engine
        .inspect_machine(InspectMachineRequest::new(operation('3'), instance.clone()))
        .expect("inspect after restart");
    command_engine
        .execute_machine(execute_request(operation('4'), instance.clone()))
        .expect("execute after restart");
    drop(command_engine);

    let mut replay_engine = Engine::with_state_store(backend.clone(), store.clone());
    assert!(matches!(
        replay_engine.execute_machine(execute_request(operation('4'), instance.clone())),
        Err(ManagedFailure::ReplayUnavailable(_))
    ));
    let stop = StopMachineRequest::new(operation('5'), instance.clone());
    let first = replay_engine.stop_machine(stop.clone()).expect("stop");
    drop(replay_engine);

    let mut terminal_engine = Engine::with_state_store(backend, store);
    let replay = terminal_engine
        .stop_machine(stop)
        .expect("exact stop replay");
    assert_eq!(first, replay);
    assert_eq!(
        *calls.lock().expect("call log poisoned"),
        ["resolve", "launch", "inspect", "execute", "cleanup"]
    );
}

#[test]
fn corrupt_mismatched_and_unsupported_documents_fail_before_backend_calls() {
    let (backend, calls) = TestBackend::new(Mode::Happy);
    let instance = instance();
    let valid = valid_active_record();
    let mismatched = StateRecord::from_bytes(
        String::from_utf8(valid.as_bytes().to_vec())
            .expect("state JSON")
            .replace(
                "22222222222222222222222222222222",
                "33333333333333333333333333333333",
            )
            .into_bytes(),
    )
    .expect("bounded mismatch");
    let mut unknown = valid.as_bytes().to_vec();
    unknown.pop();
    unknown.extend_from_slice(br#","unexpected":true}"#);
    for (record, expected) in [
        (
            StateRecord::from_bytes(br#"{"schema_version":2}"#.to_vec()).expect("record"),
            StateStoreFailureKind::Corrupt,
        ),
        (
            StateRecord::from_bytes(br#"{"schema_version":999}"#.to_vec()).expect("record"),
            StateStoreFailureKind::UnsupportedVersion,
        ),
        (mismatched, StateStoreFailureKind::Corrupt),
        (
            StateRecord::from_bytes(unknown).expect("bounded unknown field"),
            StateStoreFailureKind::Corrupt,
        ),
    ] {
        let store = StaticStore { record };
        let mut engine = Engine::with_state_store(backend.clone(), store);
        assert_eq!(
            engine
                .inspect_machine(InspectMachineRequest::new(operation('3'), instance.clone()))
                .expect_err("document must fail closed"),
            ManagedFailure::StateStore(expected)
        );
    }
    assert!(calls.lock().expect("call log poisoned").is_empty());
}

#[test]
fn a_full_replay_ledger_forgets_the_oldest_and_keeps_running_commands() {
    let (backend, calls) = TestBackend::new(Mode::Happy);
    let mut engine = Engine::new(backend);
    let instance = instance();
    engine
        .launch_machine(launch_request(operation('f'), instance.clone()))
        .expect("launch");
    for sequence in 1_u128..=2_048 {
        engine
            .execute_machine(execute_request(
                OperationId::new(format!("{sequence:032x}")).expect("operation"),
                instance.clone(),
            ))
            .expect("a full ledger makes room instead of refusing");
    }

    assert_eq!(
        calls
            .lock()
            .expect("call log poisoned")
            .iter()
            .filter(|call| **call == "execute")
            .count(),
        2_048
    );
}

/// The write that ends a command failed once, by itself or after it had published the record, and
/// the sandbox was released by the next command, which read the record as an abandoned one. The
/// write that begins a command has the same second case.
#[test]
fn a_command_keeps_its_sandbox_when_one_of_its_record_writes_fails() {
    for store in [
        FailingCasStore::new([3]),
        FailingCasStore::after_writing([3]),
        FailingCasStore::after_writing([2]),
    ] {
        let (backend, calls) = TestBackend::new(Mode::Happy);
        let mut engine = Engine::with_state_store(backend, store);
        engine
            .launch_machine(launch_request(operation('1'), instance()))
            .expect("launch");
        for digit in ['4', '5'] {
            engine
                .execute_machine(execute_request(operation(digit), instance()))
                .expect("the command ran and its end is recorded");
        }
        assert_eq!(
            *calls.lock().expect("call log poisoned"),
            ["resolve", "launch", "execute", "execute"]
        );
    }
}
