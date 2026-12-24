//! A terminal operation that bounds its wait for the machine's turn.

mod support;

use std::time::{Duration, Instant};

use soma::{
    Engine, InstanceId, LaunchMachineRequest, MachineShape, ManagedFailure, MemoryStateStore,
    OciImage, OperationId, PtyAnswer, PtyMachineRequest, PtyOperation, StateStore,
    StateStoreFailureKind,
};
use support::{Mode, TestBackend};

fn operation(digit: char) -> OperationId {
    OperationId::new(digit.to_string().repeat(32)).expect("operation")
}

fn open(digit: char, instance: &InstanceId) -> PtyMachineRequest {
    PtyMachineRequest::new(
        operation(digit),
        instance.clone(),
        PtyOperation::Open {
            columns: 80,
            rows: 24,
        },
    )
}

/// While a command holds the machine, a terminal call that said how long it would wait is told
/// so within that time, and the machine is not addressed. Without the bound it would wait for
/// the whole command, which a caller with a shorter timeout reads as a dead terminal.
#[test]
fn a_bounded_terminal_call_gives_up_while_another_operation_holds_the_machine() {
    let (backend, calls) = TestBackend::new(Mode::Happy);
    let store = MemoryStateStore::new();
    let mut engine = Engine::with_state_store(backend, store.clone());
    let instance = InstanceId::new("22222222222222222222222222222222").expect("instance");
    engine
        .launch_machine(LaunchMachineRequest::new(
            operation('1'),
            instance.clone(),
            OciImage::parse("node:22").expect("image"),
            MachineShape::new(1, 1_024, 8_192).expect("shape"),
        ))
        .expect("launch");
    let held = store.turn(&instance).expect("another operation's turn");

    let started = Instant::now();
    let refused = engine
        .pty_machine(open('2', &instance).within(Duration::from_millis(50)))
        .expect_err("the machine is held");

    assert_eq!(
        refused,
        ManagedFailure::StateStore(StateStoreFailureKind::Conflict)
    );
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(
        !calls.lock().expect("call log").contains(&"pty"),
        "a call that gave up still reached the machine"
    );

    drop(held);
    let opened = engine
        .pty_machine(open('3', &instance).within(Duration::ZERO))
        .expect("the machine is free");
    assert_eq!(
        opened.answer(),
        &PtyAnswer::Opened {
            columns: 80,
            rows: 24
        }
    );
}
