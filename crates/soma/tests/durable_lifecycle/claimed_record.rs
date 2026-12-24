//! What a termination that stops waiting for the Instance turn leaves in the record, and what
//! the record of a claimed launch looks like to another build.

use std::{thread, time::Duration};

use soma::{
    DestroyMachineRequest, Engine, LaunchSettlement, ManagedFailure, ManagedStateError,
    MemoryStateStore, StateStore, StateStoreFailureKind, StopMachineRequest, TerminalStatus,
};

use crate::{
    fixtures::{execute_request, instance, launch_request, operation},
    launching::cleanups,
    support::{Mode, TestBackend},
};

const GAVE_UP: ManagedFailure = ManagedFailure::StateStore(StateStoreFailureKind::Conflict);

fn bounded(
    backend: TestBackend,
    store: &MemoryStateStore,
) -> Engine<TestBackend, MemoryStateStore> {
    let mut engine = Engine::with_state_store(backend, store.clone());
    engine.bound_termination_wait(Duration::from_millis(120));
    engine
}

fn destroy(digit: char) -> DestroyMachineRequest {
    DestroyMachineRequest::new(operation(digit), instance())
}

fn record(store: &MemoryStateStore) -> String {
    let stored = store.clone().load(&instance()).expect("load");
    String::from_utf8(stored.expect("a record").record().as_bytes().to_vec()).expect("JSON")
}

/// An older build refuses a field it does not know, so the mark is written only on a claimed
/// launch: every other launching record is byte for byte what earlier builds wrote and read.
#[test]
fn only_a_claimed_launch_carries_the_mark_and_it_is_read_back() {
    let (backend, calls) = TestBackend::new(Mode::CleanupFailsOnce);
    let (launching, gate) = backend.clone().with_launch_gate();
    let store = MemoryStateStore::new();
    let launcher = {
        let store = store.clone();
        thread::spawn(move || {
            Engine::with_state_store(launching, store)
                .launch_machine(launch_request(operation('1'), instance()))
        })
    };
    gate.wait_until_started();
    let unmarked = record(&store);
    assert!(!unmarked.contains("ending"), "{unmarked}");

    let mut engine = bounded(backend.clone(), &store);
    assert_eq!(
        engine.destroy_machine(destroy('2')).expect_err("held"),
        GAVE_UP
    );
    let marked = record(&store);
    assert_eq!(marked.replace(r#","ending":true"#, ""), unmarked);
    assert_ne!(marked, unmarked);

    // The launch cannot release what it built, so the record stays as the claim left it.
    gate.release();
    launcher
        .join()
        .expect("launcher joins")
        .expect_err("the claimed launch does not publish");
    assert_eq!(record(&store), marked);

    // Nothing is launched over a claimed launch, and a stop does not end a machine that was
    // never published: a destroy does.
    let repeat = engine.launch_machine(launch_request(operation('1'), instance()));
    assert_eq!(
        repeat.expect_err("the launch was claimed"),
        ManagedFailure::State(ManagedStateError::OperationConflict)
    );
    let stop = engine.stop_machine(StopMachineRequest::new(operation('5'), instance()));
    assert_eq!(
        stop.expect_err("no machine was published to stop"),
        ManagedFailure::State(ManagedStateError::RecoveryRequired)
    );

    // Both shapes are read by a process that never wrote them.
    for stored in [unmarked, marked] {
        let mut copy = MemoryStateStore::new();
        let bytes = soma::StateRecord::from_bytes(stored.into_bytes()).expect("record");
        copy.create(&instance(), bytes).expect("create");
        let mut reader = Engine::with_state_store(backend.clone(), copy);
        assert_eq!(
            reader.launch_settlement(&instance(), &operation('1')),
            Ok(LaunchSettlement::Unsettled)
        );
        let destroyed = reader.destroy_machine(destroy('2')).expect("destroy");
        assert_eq!(
            destroyed.receipt().terminal_status(),
            &TerminalStatus::Destroyed
        );
    }
    assert_eq!(cleanups(&calls), 3);
}

/// The claim lands before the backend refuses the launch for want of a prepared machine. Such a
/// refusal keeps no record, and the release was against the revision the claim had moved, so
/// the record stayed launching and claimed with nothing behind it.
#[test]
fn a_claimed_launch_that_built_nothing_still_releases_its_record() {
    let (backend, _) = TestBackend::new(Mode::Happy);
    let (launching, gate) = backend.clone().with_launch_gate();
    let store = MemoryStateStore::new();
    let launcher = {
        let store = store.clone();
        thread::spawn(move || {
            let request = launch_request(operation('1'), instance()).with_require_prepared(true);
            Engine::with_state_store(launching, store).launch_machine(request)
        })
    };
    gate.wait_until_started();
    let mut engine = bounded(backend, &store);
    assert_eq!(
        engine.destroy_machine(destroy('2')).expect_err("held"),
        GAVE_UP
    );
    gate.release();
    launcher
        .join()
        .expect("launcher joins")
        .expect_err("no prepared machine");
    assert_eq!(
        engine.destroy_machine(destroy('2')).expect_err("no record"),
        ManagedFailure::State(ManagedStateError::MachineNotFound)
    );
}

/// A destroy that gave up behind a stop still in its cleanup recorded nothing. When that cleanup
/// failed the stop put the machine back to active, and commands ran on a sandbox its destroyer
/// had been told was ending. The destroy claims the machine from the stop as it gives up.
#[test]
fn a_destroy_that_gives_up_behind_a_stop_keeps_the_stop_from_putting_the_machine_back() {
    let (backend, calls) = TestBackend::new(Mode::CleanupFailsOnce);
    let store = MemoryStateStore::new();
    let mut engine = bounded(backend.clone(), &store);
    engine
        .launch_machine(launch_request(operation('1'), instance()))
        .expect("launch");
    let (stopping, gate) = backend.with_cleanup_gate();
    let stopper = {
        let store = store.clone();
        thread::spawn(move || {
            Engine::with_state_store(stopping, store)
                .stop_machine(StopMachineRequest::new(operation('2'), instance()))
        })
    };
    gate.wait_until_started();
    assert_eq!(
        engine.destroy_machine(destroy('5')).expect_err("held"),
        GAVE_UP
    );
    gate.release();
    stopper
        .join()
        .expect("stopper joins")
        .expect_err("the stop could not release the machine");

    engine
        .execute_machine(execute_request(operation('4'), instance()))
        .expect_err("the machine is being destroyed");
    assert!(
        !calls
            .lock()
            .expect("call log poisoned")
            .contains(&"execute"),
        "a command ran on a machine a destroy had claimed"
    );
    let destroyed = engine.destroy_machine(destroy('5')).expect("destroy");
    assert_eq!(
        destroyed.receipt().terminal_status(),
        &TerminalStatus::Destroyed
    );
}

/// The second destroy took the record of the first, which then released the machine and could not
/// record it: both callers were told their destroy failed, and nothing said it was done.
#[test]
fn a_destroy_that_gives_up_behind_another_destroy_leaves_it_to_finish() {
    let (backend, calls) = TestBackend::new(Mode::Happy);
    let store = MemoryStateStore::new();
    let mut engine = bounded(backend.clone(), &store);
    engine
        .launch_machine(launch_request(operation('1'), instance()))
        .expect("launch");
    let (destroying, gate) = backend.with_cleanup_gate();
    let first = {
        let store = store.clone();
        thread::spawn(move || {
            Engine::with_state_store(destroying, store).destroy_machine(destroy('2'))
        })
    };
    gate.wait_until_started();
    let ending = record(&store);
    assert_eq!(
        engine.destroy_machine(destroy('5')).expect_err("held"),
        GAVE_UP
    );
    assert_eq!(record(&store), ending);
    gate.release();
    first
        .join()
        .expect("first joins")
        .expect("the first destroy records its end");

    engine
        .destroy_machine(destroy('5'))
        .expect("the second, sent again, finds it done");
    assert_eq!(cleanups(&calls), 1);
}

/// A destroy that keeps published checkpoints was sent to the engine as a stop that ends commands,
/// so two of those failed each other in the same way.
#[test]
fn a_stop_that_gives_up_behind_another_stop_leaves_it_to_finish() {
    let stop = |digit| StopMachineRequest::new(operation(digit), instance()).ending_commands();
    let (backend, calls) = TestBackend::new(Mode::Happy);
    let store = MemoryStateStore::new();
    let mut engine = bounded(backend.clone(), &store);
    engine
        .launch_machine(launch_request(operation('1'), instance()))
        .expect("launch");
    let (stopping, gate) = backend.with_cleanup_gate();
    let first = {
        let (store, stop) = (store.clone(), stop('2'));
        thread::spawn(move || Engine::with_state_store(stopping, store).stop_machine(stop))
    };
    gate.wait_until_started();
    let ending = record(&store);
    assert_eq!(engine.stop_machine(stop('5')).expect_err("held"), GAVE_UP);
    assert_eq!(record(&store), ending);
    gate.release();
    first
        .join()
        .expect("first joins")
        .expect("the first stop records its end");
    assert_eq!(cleanups(&calls), 1);
}

/// A destroy that stops waiting never answers as held over a record that needs no turn. With
/// no record there is no Instance, whoever holds the turn: a launch that has the turn and has
/// not written its record began after that answer. An Instance that has ended is destroyed
/// against the revision read, so a start that had read the stopped record is refused.
#[test]
fn a_destroy_that_gives_up_answers_from_a_record_that_needs_no_turn() {
    let (backend, _) = TestBackend::new(Mode::Happy);
    let store = MemoryStateStore::new();
    let mut engine = bounded(backend, &store);

    let held = store.turn(&instance()).expect("a launch about to write");
    assert_eq!(
        engine.destroy_machine(destroy('5')).expect_err("no record"),
        ManagedFailure::State(ManagedStateError::MachineNotFound)
    );
    drop(held);

    engine
        .launch_machine(launch_request(operation('1'), instance()))
        .expect("launch");
    engine
        .stop_machine(StopMachineRequest::new(operation('2'), instance()))
        .expect("stop");
    let held = store.turn(&instance()).expect("a start still in admission");
    let destroyed = engine
        .destroy_machine(destroy('5'))
        .expect("an ended Instance is destroyed without the turn");
    assert_eq!(
        destroyed.receipt().terminal_status(),
        &TerminalStatus::Destroyed
    );
    drop(held);
    assert_eq!(
        engine
            .restore_machine(launch_request(operation('6'), instance()), &operation('a'))
            .expect_err("the stopped record a start would restore is gone"),
        ManagedFailure::State(ManagedStateError::OperationConflict)
    );
}
