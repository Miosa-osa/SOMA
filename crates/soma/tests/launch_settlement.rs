//! What a record says became of a launch whose caller did not live to read its answer.
//!
//! A resume marks the Suspension it launches from, and a later process settles the mark from
//! the Instance's record: an Instance that ran spent the Suspension, and one that never did
//! left it whole. Reading "ran" off the mere existence of an ended record destroyed the
//! Suspension of a launch that had failed.

mod support;

use soma::{
    DestroyMachineRequest, Engine, InstanceId, LaunchMachineRequest, LaunchSettlement,
    MachineShape, MemoryStateStore, OciImage, OperationId,
};
use support::{Mode, TestBackend};

fn operation(digit: char) -> OperationId {
    OperationId::new(digit.to_string().repeat(32)).expect("operation")
}

fn instance() -> InstanceId {
    InstanceId::new("22222222222222222222222222222222").expect("instance")
}

/// Launches the Instance on a backend in `mode` and answers the engine that tried.
fn launched_with(mode: Mode) -> Engine<TestBackend> {
    let (backend, _) = TestBackend::new(mode);
    let mut engine = Engine::with_state_store(backend, MemoryStateStore::new());
    let _outcome = engine.launch_machine(LaunchMachineRequest::new(
        operation('1'),
        instance(),
        OciImage::parse("node:22").expect("image"),
        MachineShape::new(1, 1_024, 8_192).expect("shape"),
    ));
    engine
}

fn settlement(engine: &mut Engine<TestBackend>) -> LaunchSettlement {
    engine
        .launch_settlement(&instance(), &operation('1'))
        .expect("a readable record")
}

#[test]
fn a_launch_that_failed_and_released_its_host_never_ran() {
    let mut engine = launched_with(Mode::LaunchFailure);

    assert_eq!(settlement(&mut engine), LaunchSettlement::NeverRan);
}

#[test]
fn a_failed_launch_that_still_holds_something_is_not_settled() {
    let mut engine = launched_with(Mode::RollbackIncomplete);

    assert_eq!(settlement(&mut engine), LaunchSettlement::Unsettled);
}

#[test]
fn an_instance_that_launched_ran_and_still_did_after_it_was_destroyed() {
    let mut engine = launched_with(Mode::Happy);
    assert_eq!(settlement(&mut engine), LaunchSettlement::Ran);

    engine
        .destroy_machine(DestroyMachineRequest::new(operation('2'), instance()))
        .expect("destroy");

    assert_eq!(settlement(&mut engine), LaunchSettlement::Ran);
}

#[test]
fn an_identity_nothing_was_launched_as_has_no_record() {
    let (backend, _) = TestBackend::new(Mode::Happy);
    let mut engine = Engine::with_state_store(backend, MemoryStateStore::new());

    assert_eq!(settlement(&mut engine), LaunchSettlement::NoRecord);
}

/// A record of another launch of the same identity keeps nothing of the one asked about.
#[test]
fn a_record_of_another_launch_does_not_settle_this_one() {
    let mut engine = launched_with(Mode::Happy);

    assert_eq!(
        engine
            .launch_settlement(&instance(), &operation('9'))
            .expect("a readable record"),
        LaunchSettlement::Unsettled
    );
}
