//! What a record says of a launch made over a stopped record of the same Instance.
//!
//! The stopped record is of the machine an earlier launch ran. Reading "ran" off it for the launch
//! made over it destroyed the Suspension of a resume that never produced a machine.

use soma::{
    BackendFailureKind, DestroyMachineRequest, Engine, FailurePhase, LaunchMachineRequest,
    LaunchSettlement, MachineName, ManagedFailure, RunFailureKind, StateStore, StopMachineRequest,
};

use crate::{
    fixtures::{FailingCasStore, instance, launch_request, operation},
    support::{Mode, TestBackend},
};

pub(super) fn request(digit: char) -> LaunchMachineRequest {
    launch_request(operation(digit), instance())
        .with_name(MachineName::parse("tenant-a").expect("owner"))
}

/// Launches the Instance as operation 1 and stops it as operation 2.
pub(super) fn stopped<S: StateStore + Clone>(store: &S) {
    let (backend, _) = TestBackend::new(Mode::Happy);
    let mut engine = Engine::with_state_store(backend, store.clone());
    engine.launch_machine(request('1')).expect("launch");
    engine
        .stop_machine(StopMachineRequest::new(operation('2'), instance()))
        .expect("stop");
}

fn settlement<S: StateStore>(
    engine: &mut Engine<TestBackend, S>,
    launch: char,
) -> LaunchSettlement {
    engine
        .launch_settlement(&instance(), &operation(launch))
        .expect("a readable record")
}

#[test]
fn a_failed_launch_over_a_stopped_record_is_not_read_as_having_run() {
    let store = soma::MemoryStateStore::new();
    stopped(&store);
    let (backend, _) = TestBackend::new(Mode::LaunchFailure);
    let mut engine = Engine::with_state_store(backend, store);
    engine
        .restore_machine(request('3'), &operation('a'))
        .expect_err("the backend refuses the launch");

    // The stopped record is back, and it is of the first launch alone.
    assert_eq!(settlement(&mut engine, '3'), LaunchSettlement::Unsettled);
    assert_eq!(settlement(&mut engine, '1'), LaunchSettlement::Ran);
}

/// The record was replaced first, and a volume store that could not say that nothing had been
/// staged then kept the sandbox unfinished, so its good checkpoints were out of reach.
#[test]
fn a_restore_of_a_checkpoint_that_is_gone_leaves_the_stopped_record_alone() {
    let mut store = soma::MemoryStateStore::new();
    stopped(&store);
    let before = store.load(&instance()).expect("readable").expect("stopped");
    let (backend, calls) = TestBackend::new(Mode::CheckpointGone);
    let mut engine = Engine::with_state_store(backend, store.clone());
    let refused = engine
        .restore_machine(request('3'), &operation('a'))
        .expect_err("the checkpoint is not there");
    let ManagedFailure::Operation(refused) = refused else {
        panic!("it is answered as the launch would answer it");
    };
    assert_eq!(
        refused.kind(),
        RunFailureKind::Backend {
            phase: FailurePhase::Launch,
            kind: BackendFailureKind::WorkloadRejected
        }
    );
    assert_eq!(*calls.lock().expect("calls"), ["resolve"]);
    assert_eq!(
        store.load(&instance()).expect("readable").expect("stopped"),
        before
    );

    let (backend, calls) = TestBackend::new(Mode::Happy);
    let mut engine = Engine::with_state_store(backend, store);
    for _ in 0..2 {
        engine
            .restore_machine(request('4'), &operation('b'))
            .expect("another checkpoint is restored, and replayed");
    }
    let calls = calls.lock().expect("calls");
    assert_eq!(calls.iter().filter(|call| **call == "recorded").count(), 2);
}

/// The backend built and ran the machine, and only the write that would have published it
/// failed. The record left launching is the same one a launch that never reached the backend
/// leaves, so it does not say the launch never ran, whatever became of the machine's host since.
/// Reading "never ran" off a host that had gone let a Suspension be resumed a second time.
#[test]
fn a_launch_left_launching_is_not_read_as_never_ran_once_its_host_is_gone() {
    // The fifth exchange is the one that would publish the restored machine as running.
    let store = FailingCasStore::new([5]);
    stopped(&store);
    let (backend, calls) = TestBackend::new(Mode::Happy);
    let mut first = Engine::with_state_store(backend, store.clone());
    first
        .restore_machine(request('3'), &operation('a'))
        .expect_err("the launch is left unfinished");
    assert!(
        calls
            .lock()
            .expect("call log poisoned")
            .contains(&"launch_checkpoint"),
        "the backend ran the machine before the record could say so"
    );
    drop(first);

    let (live, _) = TestBackend::new(Mode::Happy);
    let mut restarted = Engine::with_state_store(live, store.clone());
    assert_eq!(settlement(&mut restarted, '3'), LaunchSettlement::Unsettled);
    // The machine stopped under the launch did run, whatever becomes of the launch over it.
    assert_eq!(settlement(&mut restarted, '1'), LaunchSettlement::Ran);

    let (gone, _) = TestBackend::new(Mode::Crashed);
    let mut restarted = Engine::with_state_store(gone, store);
    assert_eq!(settlement(&mut restarted, '3'), LaunchSettlement::Unsettled);
}

/// A destroy over a record left launching rolls back whatever the launch built, which may be a
/// machine that ran, so the destroyed record does not settle the launch as one that never ran.
#[test]
fn a_destroy_over_a_launch_left_launching_does_not_settle_it_as_never_ran() {
    // The first exchange of a fresh launch is the one that publishes its machine.
    let store = FailingCasStore::new([1]);
    let (backend, _) = TestBackend::new(Mode::Happy);
    let mut first = Engine::with_state_store(backend, store.clone());
    first
        .launch_machine(request('3'))
        .expect_err("the launch is left unfinished");
    drop(first);

    let (gone, _) = TestBackend::new(Mode::Crashed);
    let mut restarted = Engine::with_state_store(gone, store);
    assert_eq!(settlement(&mut restarted, '3'), LaunchSettlement::Unsettled);
    restarted
        .destroy_machine(DestroyMachineRequest::new(operation('4'), instance()))
        .expect("the destroy rolls the launch back");
    assert_eq!(settlement(&mut restarted, '3'), LaunchSettlement::Unsettled);
}

/// Leaves the fresh launch 3 launching over a machine the backend built and ran: only the write
/// that would have published it fails.
fn ran_unpublished() -> FailingCasStore {
    // The first exchange of a fresh launch is the one that publishes its machine.
    let store = FailingCasStore::new([1]);
    let (backend, calls) = TestBackend::new(Mode::Happy);
    Engine::with_state_store(backend, store.clone())
        .launch_machine(request('3'))
        .expect_err("the launch is left unfinished");
    assert!(calls.lock().expect("call log poisoned").contains(&"launch"));
    store
}

/// The same launch sent again rolls back the machine the first attempt ran. When the repeat then
/// fails, its failure is the launch's own recorded end with its cleanup complete, which read as
/// a launch that never ran and let a Suspension be resumed a second time.
#[test]
fn a_repeat_that_fails_over_an_attempt_that_ran_does_not_settle_the_launch_as_never_ran() {
    let store = ran_unpublished();
    let (failing, calls) = TestBackend::new(Mode::LaunchFailure);
    let mut engine = Engine::with_state_store(failing, store);
    engine
        .launch_machine(request('3'))
        .expect_err("the backend refuses the repeat");
    assert!(
        calls
            .lock()
            .expect("call log poisoned")
            .contains(&"cleanup"),
        "the repeat rolled back what the first attempt left"
    );
    assert_eq!(settlement(&mut engine, '3'), LaunchSettlement::Unsettled);

    // Nor does a destroy of the failed record, nor the launch sent once more after it.
    engine
        .destroy_machine(DestroyMachineRequest::new(operation('4'), instance()))
        .expect("destroy");
    assert_eq!(settlement(&mut engine, '3'), LaunchSettlement::Unsettled);
    engine
        .launch_machine(request('3'))
        .expect_err("the backend refuses the launch again");
    assert_eq!(settlement(&mut engine, '3'), LaunchSettlement::Unsettled);
}

/// A repeat refused for want of a prepared machine built nothing, and a refusal that built
/// nothing releases its record. Released, the record of a launch whose first attempt ran read
/// as a launch that never began.
#[test]
fn a_repeat_refused_for_want_of_a_prepared_machine_keeps_the_record_of_an_attempt_that_ran() {
    let store = ran_unpublished();
    let (backend, _) = TestBackend::new(Mode::Happy);
    let mut engine = Engine::with_state_store(backend, store);
    engine
        .launch_machine(request('3').with_require_prepared(true))
        .expect_err("no prepared machine is offered");
    assert_eq!(settlement(&mut engine, '3'), LaunchSettlement::Unsettled);

    // The same operation is still admitted again, without the requirement, and settles it.
    engine
        .launch_machine(request('3'))
        .expect("the launch is admitted again");
    assert_eq!(settlement(&mut engine, '3'), LaunchSettlement::Ran);
}
