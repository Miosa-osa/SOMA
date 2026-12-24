//! What a record says of a launch made over a stopped record of the same Instance.
//!
//! The stopped record is of the machine an earlier launch ran. Reading "ran" off it for the launch
//! made over it destroyed the Suspension of a resume that never produced a machine.

use soma::{
    Engine, LaunchMachineRequest, LaunchSettlement, MachineName, StateStore, StopMachineRequest,
};

use crate::{
    fixtures::{FailingCasStore, instance, launch_request, operation},
    support::{Mode, TestBackend},
};

fn request(digit: char) -> LaunchMachineRequest {
    launch_request(operation(digit), instance())
        .with_name(MachineName::parse("tenant-a").expect("owner"))
}

/// Launches the Instance as operation 1 and stops it as operation 2.
fn stopped<S: StateStore + Clone>(store: &S) {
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

#[test]
fn a_launch_left_launching_over_a_stopped_record_is_settled_by_its_host_alone() {
    // The fifth exchange is the one that would publish the restored machine as running.
    let store = FailingCasStore::new([5]);
    stopped(&store);
    let (backend, _) = TestBackend::new(Mode::Happy);
    let mut first = Engine::with_state_store(backend, store.clone());
    first
        .restore_machine(request('3'), &operation('a'))
        .expect_err("the launch is left unfinished");
    drop(first);

    let (live, _) = TestBackend::new(Mode::Happy);
    let mut restarted = Engine::with_state_store(live, store.clone());
    assert_eq!(settlement(&mut restarted, '3'), LaunchSettlement::Unsettled);
    // The machine stopped under the launch did run, whatever becomes of the launch over it.
    assert_eq!(settlement(&mut restarted, '1'), LaunchSettlement::Ran);

    let (gone, _) = TestBackend::new(Mode::Crashed);
    let mut restarted = Engine::with_state_store(gone, store);
    assert_eq!(settlement(&mut restarted, '3'), LaunchSettlement::NeverRan);
}
