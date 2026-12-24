//! What a destroy, a repeat of the same create and a start do while another operation holds the
//! Instance turn: behind a launch that is still in flight, behind the command that took the
//! turn as that launch ended, and behind a call that only reads the record of an ended Instance.

use std::{
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

use soma::{
    DestroyMachineRequest, Engine, LaunchSettlement, MachineLaunch, ManagedFailure,
    ManagedStateError, MemoryStateStore, RunFailureKind, StateStore, StateStoreFailureKind,
    TerminalStatus,
};

use crate::{
    fixtures::{
        BeforeFirstWait, command_ended, execute_request, instance, launch_request, operation,
    },
    launching::cleanups,
    support::{Mode, TestBackend},
};

const LAUNCHING: ManagedFailure = ManagedFailure::State(ManagedStateError::RecoveryRequired);

type Launcher = thread::JoinHandle<Result<MachineLaunch, ManagedFailure>>;

fn spawn_launch(backend: &TestBackend, store: &MemoryStateStore) -> Launcher {
    let (backend, store) = (backend.clone(), store.clone());
    thread::spawn(move || {
        Engine::with_state_store(backend, store)
            .launch_machine(launch_request(operation('1'), instance()))
    })
}

fn destroy(digit: char) -> DestroyMachineRequest {
    DestroyMachineRequest::new(operation(digit), instance())
}

/// A destroy that gave up behind a launch had recorded nothing, so the launch published a
/// machine nobody was ending: a caller that took the refusal for "being ended" kept a running
/// sandbox. The destroy now marks the record as it gives up. The launch cannot publish over the
/// mark, releases what it built, records its own failure and says a termination claimed it.
#[test]
fn a_destroy_that_gives_up_behind_a_launch_keeps_the_launch_from_publishing() {
    let (backend, calls) = TestBackend::new(Mode::Happy);
    let (launching, gate) = backend.clone().with_launch_gate();
    let store = MemoryStateStore::new();
    let launcher = spawn_launch(&launching, &store);
    gate.wait_until_started();

    let mut engine = Engine::with_state_store(backend, store);
    engine.bound_termination_wait(Duration::from_millis(120));
    assert_eq!(
        engine
            .destroy_machine(destroy('2'))
            .expect_err("the launch still holds the Instance"),
        ManagedFailure::StateStore(StateStoreFailureKind::Conflict)
    );
    // The same create sent again does not roll back the machine a live launch is building.
    let repeat = engine.launch_machine(launch_request(operation('1'), instance()));
    assert_eq!(repeat.expect_err("the launch is in flight"), LAUNCHING);
    assert_eq!(cleanups(&calls), 0, "nothing is released under a launch");

    gate.release();
    let ManagedFailure::Operation(unpublished) = launcher
        .join()
        .expect("launcher joins")
        .expect_err("the launch published a machine a destroy had given up on")
    else {
        panic!("the launch that could not publish answers with its receipt");
    };
    assert_eq!(unpublished.kind(), RunFailureKind::LaunchClaimed);
    assert!(unpublished.receipt().cleanup().is_complete());
    assert_eq!(cleanups(&calls), 1, "the launch releases what it built");
    // The backend had answered with a machine, so its guest ran whatever became of the launch.
    assert_eq!(
        engine.launch_settlement(&instance(), &operation('1')),
        Ok(LaunchSettlement::Unsettled)
    );

    // The launch ended its own record, so nothing is left launching for a caller to wait on:
    // the same create is answered with the failure's receipt, every time it is sent.
    let command = engine.execute_machine(execute_request(operation('4'), instance()));
    assert_eq!(
        command.expect_err("no machine was published"),
        ManagedFailure::State(ManagedStateError::MachineStopped)
    );
    let ManagedFailure::ReplayUnavailable(replayed) = engine
        .launch_machine(launch_request(operation('1'), instance()))
        .expect_err("the claimed launch is over")
    else {
        panic!("the same create is answered from the record of its failure");
    };
    assert_eq!(replayed.receipt(), Some(unpublished.receipt()));
    assert!(
        !calls
            .lock()
            .expect("call log poisoned")
            .contains(&"execute")
    );

    let destroyed = engine.destroy_machine(destroy('2')).expect("destroy");
    assert_eq!(
        destroyed.receipt().terminal_status(),
        &TerminalStatus::Destroyed
    );
    assert_eq!(cleanups(&calls), 1, "nothing is released a second time");
    engine
        .launch_machine(launch_request(operation('3'), instance()))
        .expect("a new create takes the destroyed identity");
}

/// A destroy that arrived while the backend was still building the machine rolled back nothing,
/// recorded the Instance as destroyed, and left the machine the backend then built running under
/// no record. The launch holds the Instance turn, so a destroy that is still waiting when the
/// launch ends takes the turn after it and releases the machine that was built.
#[test]
fn a_destroy_still_waiting_when_a_launch_ends_releases_the_machine_it_built() {
    let (backend, calls) = TestBackend::new(Mode::Happy);
    let (launching, gate) = backend.clone().with_launch_gate();
    let store = MemoryStateStore::new();
    let launcher = spawn_launch(&launching, &store);
    gate.wait_until_started();

    let destroyer = {
        let mut engine = Engine::with_state_store(backend, store);
        thread::spawn(move || engine.destroy_machine(destroy('2')))
    };
    thread::sleep(Duration::from_millis(300));
    assert!(!destroyer.is_finished(), "the launch holds the Instance");
    assert_eq!(cleanups(&calls), 0, "nothing is released under a launch");

    gate.release();
    launcher
        .join()
        .expect("launcher joins")
        .expect("a destroy that keeps waiting lets the launch publish");
    let ended = destroyer.join().expect("destroyer joins").expect("destroy");
    assert_eq!(
        ended.receipt().terminal_status(),
        &TerminalStatus::Destroyed
    );
    assert_eq!(
        *calls.lock().expect("call log poisoned"),
        ["resolve", "launch", "cleanup"]
    );
}

/// A destroy read the record once, found it launching, and then only waited for the turn. A
/// command that took the turn as the launch let it go was therefore never ended: the destroy sat
/// behind it for its whole bound. The destroy reads the record again while it waits, so it ends
/// the command that got in ahead of it.
#[test]
fn a_destroy_behind_a_launch_ends_the_command_that_took_the_turn_first() {
    let (backend, calls) = TestBackend::new(Mode::Happy);
    let (launching, launch_gate) = backend.clone().with_launch_gate();
    let (hanging, command_gate) = backend.clone().with_execute_gate();
    let store = MemoryStateStore::new();
    let launcher = spawn_launch(&launching, &store);
    launch_gate.wait_until_started();

    // The destroy has read the launching record and is about to wait. The launch publishes and
    // a command takes the turn before the destroy asks for it.
    let worker = Arc::new(Mutex::new(None));
    let first_wait = {
        let (store, worker, started) = (store.clone(), worker.clone(), command_gate.clone());
        move || {
            launch_gate.release();
            launcher
                .join()
                .expect("launcher joins")
                .expect("the launch publishes its machine");
            let mut engine = Engine::with_state_store(hanging, store);
            let command = thread::spawn(move || {
                engine.execute_machine(execute_request(operation('4'), instance()))
            });
            started.wait_until_started();
            *worker.lock().expect("worker poisoned") = Some(command);
        }
    };
    // The command only returns, as it does on a real host, once its machine has been released.
    let host = {
        let (calls, released, store) = (calls.clone(), command_gate, store.clone());
        thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(20);
            let gone = || cleanups(&calls) > 0 && command_ended(&store);
            while !gone() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(5));
            }
            released.release();
            gone()
        })
    };

    let mut engine = Engine::with_state_store(backend, BeforeFirstWait::new(store, first_wait));
    engine.bound_termination_wait(Duration::from_secs(2));
    let destroyed = engine.destroy_machine(destroy('2'));
    assert!(
        host.join().expect("host joins"),
        "the destroy waited behind the command instead of releasing its machine"
    );
    assert_eq!(
        destroyed.expect("destroy").receipt().terminal_status(),
        &TerminalStatus::Destroyed
    );
    let command = worker.lock().expect("worker poisoned").take();
    command
        .expect("the command ran")
        .join()
        .expect("worker joins")
        .expect_err("the command's machine was destroyed under it");
}

/// A command sent to an Instance that has ended holds the turn for the one read that refuses
/// it. A create of the same identity that met it was refused as a conflict nobody retries,
/// where it was admitted before a launch took the turn at all. It waits for that holder now, and
/// one that never lets go is answered as something to ask again.
#[test]
fn a_create_over_an_ended_instance_waits_for_a_call_that_is_only_reading_its_record() {
    let (backend, _) = TestBackend::new(Mode::Happy);
    let store = MemoryStateStore::new();
    let mut engine = Engine::with_state_store(backend, store.clone());
    engine
        .launch_machine(launch_request(operation('1'), instance()))
        .expect("launch");
    engine.destroy_machine(destroy('2')).expect("destroy");

    let held = store.turn(&instance()).expect("a call reading the record");
    let reader = thread::spawn(move || {
        thread::sleep(Duration::from_millis(150));
        drop(held);
    });
    engine
        .launch_machine(launch_request(operation('3'), instance()))
        .expect("the create is admitted once the reader lets go");
    reader.join().expect("reader joins");
    engine.destroy_machine(destroy('5')).expect("destroy");

    let held = store
        .turn(&instance())
        .expect("a holder that never lets go");
    let stuck = engine.launch_machine(launch_request(operation('6'), instance()));
    assert_eq!(stuck.expect_err("the Instance is held"), LAUNCHING);
    drop(held);
}
