//! What becomes of a launch over a stopped record once a termination that stopped waiting for
//! it has claimed it: the destroy a host sends as a stop because the Instance keeps published
//! checkpoints, a destroy proper, a claim that lands before the backend fails, and a rollback
//! that cannot finish.

use std::{thread, time::Duration};

use soma::{
    DestroyMachineRequest, Engine, MachineLaunch, ManagedFailure, ManagedStateError,
    MemoryStateStore, RunFailureKind, StateStoreFailureKind, StopMachineRequest, TerminalStatus,
};

use crate::{
    fixtures::{execute_request, instance, operation},
    launching::cleanups,
    settlement::{request, stopped},
    support::{CallGate, Mode, TestBackend},
};

const GAVE_UP: ManagedFailure = ManagedFailure::StateStore(StateStoreFailureKind::Conflict);
const REFUSED: ManagedFailure = ManagedFailure::State(ManagedStateError::OperationConflict);

type Calls = std::sync::Arc<std::sync::Mutex<Vec<&'static str>>>;
type Launcher = thread::JoinHandle<Result<MachineLaunch, ManagedFailure>>;

/// A stopped Instance whose restore, as operation 3, is held inside the backend.
fn restoring(mode: Mode, store: &MemoryStateStore) -> (TestBackend, Calls, CallGate, Launcher) {
    stopped(store);
    let (backend, calls) = TestBackend::new(mode);
    let (gated, gate) = backend.clone().with_launch_gate();
    let store = store.clone();
    let launcher = thread::spawn(move || {
        Engine::with_state_store(gated, store).restore_machine(request('3'), &operation('a'))
    });
    gate.wait_until_started();
    (backend, calls, gate, launcher)
}

fn bounded(
    backend: TestBackend,
    store: &MemoryStateStore,
) -> Engine<TestBackend, MemoryStateStore> {
    let mut engine = Engine::with_state_store(backend, store.clone());
    engine.bound_termination_wait(Duration::from_millis(120));
    engine
}

/// The stop a host sends for the destroy of an Instance that keeps checkpoints.
fn stop_ending_commands(digit: char) -> StopMachineRequest {
    StopMachineRequest::new(operation(digit), instance()).ending_commands()
}

fn claimed(launcher: Launcher) -> RunFailureKind {
    match launcher.join().expect("launcher joins") {
        Err(ManagedFailure::Operation(failure)) => failure.kind(),
        other => panic!("the claimed launch published or lost its receipt: {other:?}"),
    }
}

fn never_executed(calls: &Calls) -> bool {
    !calls
        .lock()
        .expect("call log poisoned")
        .contains(&"execute")
}

/// The destroy of an Instance with published checkpoints is sent as a stop that ends commands.
/// Behind a restore still in flight that stop recorded nothing as it gave up, so the restore
/// published a running machine under a destroy its caller had been told was under way.
#[test]
fn a_stop_that_ends_commands_and_gives_up_behind_a_restore_keeps_it_from_publishing() {
    let store = MemoryStateStore::new();
    let (backend, calls, gate, launcher) = restoring(Mode::Happy, &store);
    let mut engine = bounded(backend, &store);
    assert_eq!(
        engine
            .stop_machine(stop_ending_commands('5'))
            .expect_err("the restore still holds the Instance"),
        GAVE_UP
    );

    gate.release();
    assert_eq!(claimed(launcher), RunFailureKind::LaunchClaimed);
    assert_eq!(cleanups(&calls), 1, "the restore releases what it built");
    engine
        .execute_machine(execute_request(operation('4'), instance()))
        .expect_err("no machine was published");
    assert!(never_executed(&calls));

    // The stopped record is back, so the stop sent again is answered as stopped and a later
    // start is a new launch of a stopped Instance.
    let stop = engine
        .stop_machine(stop_ending_commands('5'))
        .expect("the Instance is stopped");
    assert_eq!(stop.receipt().terminal_status(), &TerminalStatus::Stopped);
    engine
        .restore_machine(request('6'), &operation('a'))
        .expect("a start after the stop is admitted");
}

/// A destroy proper behind the same restore: the restore does not publish, and the destroy sent
/// again ends the Instance the restore was made over.
#[test]
fn a_destroy_that_gives_up_behind_a_restore_keeps_it_from_publishing() {
    let store = MemoryStateStore::new();
    let (backend, calls, gate, launcher) = restoring(Mode::Happy, &store);
    let mut engine = bounded(backend, &store);
    let destroy = || DestroyMachineRequest::new(operation('5'), instance());
    assert_eq!(
        engine.destroy_machine(destroy()).expect_err("held"),
        GAVE_UP
    );

    gate.release();
    assert_eq!(claimed(launcher), RunFailureKind::LaunchClaimed);
    assert!(never_executed(&calls));
    let destroyed = engine.destroy_machine(destroy()).expect("destroy");
    assert_eq!(
        destroyed.receipt().terminal_status(),
        &TerminalStatus::Destroyed
    );
    assert_eq!(
        engine
            .restore_machine(request('6'), &operation('a'))
            .expect_err("a destroyed Instance is not started"),
        REFUSED
    );
}

/// The claim lands while the backend is still working and the backend then fails. The launch
/// wrote its end against the revision it had admitted, which the claim had moved, so the stopped
/// record was never put back and the Instance read as launching for good.
#[test]
fn a_restore_claimed_before_its_backend_fails_still_puts_the_stopped_record_back() {
    let store = MemoryStateStore::new();
    let (_, calls, gate, launcher) = restoring(Mode::LaunchFailure, &store);
    let (happy, _) = TestBackend::new(Mode::Happy);
    let mut engine = bounded(happy, &store);
    assert_eq!(
        engine
            .stop_machine(stop_ending_commands('5'))
            .expect_err("held"),
        GAVE_UP
    );

    gate.release();
    assert!(
        matches!(claimed(launcher), RunFailureKind::Backend { .. }),
        "the launch answers with what failed it"
    );
    assert_eq!(cleanups(&calls), 1);
    engine
        .restore_machine(request('6'), &operation('a'))
        .expect("the stopped record is back, so a start is admitted");
}

/// The claimed restore cannot release what it built. Its record stays launching and claimed, so
/// nothing is launched over a machine that may still be there. A stop finishes the rollback and
/// answers as the stop the Instance was started from; only the start itself can reconcile what
/// it staged, so the same start sent again puts the stopped record back and is refused.
#[test]
fn a_claimed_restore_that_cannot_roll_back_is_finished_by_a_stop_and_its_own_start() {
    let store = MemoryStateStore::new();
    let (backend, calls, gate, launcher) = restoring(Mode::CleanupFailsOnce, &store);
    let mut engine = bounded(backend, &store);
    assert_eq!(
        engine
            .stop_machine(stop_ending_commands('5'))
            .expect_err("held"),
        GAVE_UP
    );
    gate.release();
    assert_ne!(
        claimed(launcher),
        RunFailureKind::LaunchClaimed,
        "a machine that may still be there outranks the claim"
    );

    assert_eq!(
        engine
            .restore_machine(request('7'), &operation('a'))
            .expect_err("no other start is admitted over a claimed launch"),
        REFUSED
    );
    let stop = engine
        .stop_machine(stop_ending_commands('5'))
        .expect("the stop rolls the claimed launch back");
    assert_eq!(stop.receipt().terminal_status(), &TerminalStatus::Stopped);
    assert_eq!(
        cleanups(&calls),
        2,
        "the rollback is run again and finishes"
    );
    assert_eq!(
        engine
            .restore_machine(request('3'), &operation('a'))
            .expect_err("the claimed start reconciles and is not launched again"),
        REFUSED
    );
    assert_eq!(
        calls
            .lock()
            .expect("call log poisoned")
            .iter()
            .filter(|call| **call == "launch")
            .count(),
        1,
        "nothing was launched after the claim"
    );
    engine
        .restore_machine(request('7'), &operation('a'))
        .expect("a new start of the stopped Instance is admitted");
}
