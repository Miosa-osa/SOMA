//! What a record says became of a launch whose caller did not live to read its answer.
//!
//! A resume marks the Suspension it launches from, and a later process settles the mark from
//! the Instance's record: an Instance that ran spent the Suspension, and one that never did
//! left it whole. Reading "ran" off the mere existence of an ended record destroyed the
//! Suspension of a launch that had failed.

mod support;

use soma::{
    DestroyMachineRequest, Engine, InstanceId, LaunchMachineRequest, LaunchSettlement,
    MachineShape, ManagedFailure, ManagedStateError, MemoryStateStore, OciImage, OperationId,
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

/// The backend answered with a machine and the engine refused the answer: a guest ran.
#[test]
fn a_launch_whose_machine_was_refused_after_the_backend_built_it_is_not_settled() {
    let mut engine = launched_with(Mode::UnverifiedNetworkDenial);

    assert_eq!(settlement(&mut engine), LaunchSettlement::Unsettled);
}

fn plain() -> LaunchMachineRequest {
    LaunchMachineRequest::new(
        operation('1'),
        instance(),
        OciImage::parse("node:22").expect("image"),
        MachineShape::new(1, 1_024, 8_192).expect("shape"),
    )
}

/// A resume that reuses the operation and Instance another Suspension was resumed under was
/// answered with that one's machine, and its own Suspension was destroyed as spent.
#[test]
fn a_resume_is_never_answered_with_the_machine_of_another_suspension() {
    let resume = |suspension: &str| plain().with_resume(suspension, "/opened");
    let (backend, _) = TestBackend::new(Mode::Happy);
    let mut engine = Engine::with_state_store(backend, MemoryStateStore::new());
    let first = engine.launch_machine(resume("s1")).expect("resume");

    assert_eq!(engine.launch_machine(resume("s1")).expect("replay"), first);
    for other in [resume("s2"), plain()] {
        assert_eq!(
            engine.launch_machine(other).expect_err("another request"),
            ManagedFailure::State(ManagedStateError::MachineAlreadyExists)
        );
    }
    let mut settled = |suspension| {
        engine
            .resume_settlement(&instance(), &operation('1'), suspension)
            .expect("a readable record")
    };
    assert_eq!(settled("s1"), LaunchSettlement::Ran);
    assert_eq!(settled("s2"), LaunchSettlement::Unsettled);
}

/// A resume recorded without its Suspension, or with another option, does not match the repeat, so
/// the create that boots a lost machine again started a second guest from the same memory.
#[test]
fn a_resume_is_never_launched_again_over_the_machine_it_already_produced() {
    let resume = || plain().with_resume("s1", "/opened");
    for recorded in [plain(), resume().with_keep_alive(true)] {
        for (destroyed, refusal) in [
            (false, ManagedStateError::MachineAlreadyExists),
            (true, ManagedStateError::OperationConflict),
        ] {
            let store = MemoryStateStore::new();
            let mut engine =
                Engine::with_state_store(TestBackend::new(Mode::Happy).0, store.clone());
            engine.launch_machine(recorded.clone()).expect("launch");
            if destroyed {
                engine
                    .destroy_machine(DestroyMachineRequest::new(operation('2'), instance()))
                    .expect("destroy");
            }

            let (gone, calls) = TestBackend::new(Mode::Crashed);
            assert_eq!(
                Engine::with_state_store(gone, store)
                    .launch_machine(resume())
                    .expect_err("the machine of this resume already ran"),
                ManagedFailure::State(refusal)
            );
            let calls = calls.lock().expect("call log");
            assert!(!calls.contains(&"launch"), "{calls:?}");
        }
    }
}

/// Frozen from the commit before a Suspension joined the fingerprint: a change here refuses the
/// replay of every launch already recorded.
#[test]
fn a_launch_that_resumes_nothing_keeps_the_fingerprint_it_was_recorded_under() {
    let (backend, _) = TestBackend::new(Mode::Happy);
    let launched = Engine::new(backend)
        .launch_machine(plain())
        .expect("launch");

    assert_eq!(
        launched.receipt().request_fingerprint().as_str(),
        "sha256:0f1fb9934420477c473ba7921cb3cc21c35a18fd77944dcc4cd5a8be02c99632"
    );
}
