//! A launch that requires a prepared machine is refused by a backend that has none, with a kind
//! of its own, and leaves its operation free to be repeated (ADR 0090, ADR 0102). A repeat of a
//! launch that ran is never answered with options the machine was not launched with.

mod support;

use soma::{
    BackendFailureKind, Engine, FailurePhase, InstanceId, LaunchMachineRequest, MachineShape,
    ManagedFailure, ManagedStateError, OciImage, OperationId, RunFailureKind,
};
use support::{Mode, TestBackend};

fn launch(digit: char) -> LaunchMachineRequest {
    LaunchMachineRequest::new(
        OperationId::new(digit.to_string().repeat(32)).expect("operation"),
        InstanceId::new("22222222222222222222222222222222").expect("instance"),
        OciImage::parse("node:22").expect("image"),
        MachineShape::new(1, 1_024, 8_192).expect("shape"),
    )
}

#[test]
fn a_launch_that_requires_a_prepared_machine_is_not_served_on_demand() {
    let (backend, _) = TestBackend::new(Mode::Happy);
    let mut engine = Engine::new(backend);

    let refused = engine
        .launch_machine(launch('1').with_require_prepared(true))
        .expect_err("the backend has no prepared machine");
    let ManagedFailure::Operation(failure) = refused else {
        panic!("a refused launch carries its receipt");
    };
    assert_eq!(
        failure.kind(),
        RunFailureKind::Backend {
            phase: FailurePhase::Launch,
            kind: BackendFailureKind::PreparedPoolShort,
        }
    );

    // Nothing was built, so the refusal left no record that answers for the operation: the
    // caller repeats it, and falls back to an on-demand machine under the same operation.
    let again = engine
        .launch_machine(launch('1').with_require_prepared(true))
        .expect_err("the backend still has no prepared machine");
    assert!(matches!(again, ManagedFailure::Operation(_)));
    engine
        .launch_machine(launch('1'))
        .expect("the same operation launches on demand when that is allowed");
}

#[test]
fn a_repeated_launch_is_not_answered_with_options_the_machine_was_not_launched_with() {
    let (backend, _) = TestBackend::new(Mode::Happy);
    let mut engine = Engine::new(backend);
    engine
        .launch_machine(launch('1'))
        .expect("an on-demand launch");

    // The machine that runs was restored on demand and is not kept alive.
    let required = engine.launch_machine(launch('1').with_require_prepared(true));
    assert!(matches!(
        required,
        Err(ManagedFailure::State(ManagedStateError::OperationConflict))
    ));
    let kept = engine.launch_machine(launch('1').with_keep_alive(true));
    assert!(matches!(
        kept,
        Err(ManagedFailure::State(
            ManagedStateError::MachineAlreadyExists
        ))
    ));
    engine
        .launch_machine(launch('1'))
        .expect("the unchanged request still replays");
}

#[test]
fn a_kept_launch_replays_only_as_a_kept_launch() {
    let (backend, _) = TestBackend::new(Mode::Happy);
    let mut engine = Engine::new(backend);
    let kept = || launch('1').with_keep_alive(true);
    let first = engine.launch_machine(kept()).expect("a kept launch");
    let replay = engine.launch_machine(kept()).expect("its exact repeat");
    assert_eq!(first.receipt(), replay.receipt());
    assert!(engine.launch_machine(launch('1')).is_err());
}
