//! What becomes of the release a suspension could not complete.

use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use soma::{
    DestroyMachineRequest, DirectCommand, Engine, ExecuteMachineRequest, ExecutionLimits,
    LaunchMachineRequest, MachineRelease, MachineShape, ManagedFailure, ManagedStateError,
    OciImage, StopMachineRequest, TerminalStatus,
};

use super::{
    Capturing, Release, launch, operation,
    support::{Mode, TestBackend},
    suspend,
};

type Calls = Arc<Mutex<Vec<&'static str>>>;

fn capturing(releases: impl IntoIterator<Item = Release>) -> (Engine<Capturing>, Calls) {
    let (inner, calls) = TestBackend::new(Mode::Happy);
    let backend = Capturing {
        inner,
        fails: None,
        dies_waiting: false,
        checkpoints: Arc::default(),
        releases: releases.into_iter().collect(),
    };
    (Engine::new(backend), calls)
}

fn cleanups(calls: &Mutex<Vec<&'static str>>) -> usize {
    let calls = calls.lock().expect("call log poisoned");
    calls.iter().filter(|call| **call == "cleanup").count()
}

/// The machine was read and its release did not complete. The capture is all that is left of it,
/// so it is reported and replayed; what is owed is asked for again by whatever ends the record.
#[test]
fn a_capture_whose_release_did_not_complete_is_still_a_suspension_and_a_destroy_finishes_it() {
    let (mut engine, calls) = capturing([Release::Unconfirmed]);
    let instance = launch(&mut engine);

    let suspended = engine
        .suspend_machine(&suspend(&instance, '5'))
        .expect("the capture succeeded");
    let receipt = suspended.receipt();
    assert_eq!(receipt.terminal_status(), &TerminalStatus::Suspended);
    assert!(!receipt.cleanup().is_complete());
    assert_eq!(
        engine.suspend_machine(&suspend(&instance, '5')),
        Ok(suspended.clone())
    );
    assert_eq!(cleanups(&calls), 1);

    let destroyed = engine
        .destroy_machine(DestroyMachineRequest::new(operation('7'), instance.clone()))
        .expect("destroy");
    assert!(destroyed.receipt().cleanup().is_complete());
    assert_eq!(cleanups(&calls), 2);
    assert_eq!(
        engine.release_machine(&instance),
        Ok(MachineRelease::Released)
    );
}

/// The sweep removed the record, and the service then forgot who owned the sandbox, so no tenant
/// could name the checkpoints it had published and they stayed on the host.
#[test]
fn a_suspended_instance_keeps_its_record_until_its_checkpoints_are_discarded() {
    let (inner, _) = TestBackend::new(Mode::Happy);
    let checkpoints = Arc::new(AtomicBool::new(true));
    let mut engine = Engine::new(Capturing {
        inner,
        fails: None,
        dies_waiting: false,
        checkpoints: Arc::clone(&checkpoints),
        releases: std::collections::VecDeque::new(),
    });
    let instance = launch(&mut engine);
    engine
        .suspend_machine(&suspend(&instance, '5'))
        .expect("suspended");
    assert_eq!(engine.release_machine(&instance), Ok(MachineRelease::Kept));

    checkpoints.store(false, Ordering::SeqCst);
    assert_eq!(
        engine.release_machine(&instance),
        Ok(MachineRelease::Released)
    );
}

/// The same loss, of a sandbox whose command took its machine down. A create of its identity still
/// replaces the record, checkpoints or not.
#[test]
fn an_instance_a_command_ended_keeps_its_record_until_its_checkpoints_are_discarded() {
    let (inner, _) = TestBackend::new(Mode::CommandFailure);
    let checkpoints = Arc::new(AtomicBool::new(true));
    let mut engine = Engine::new(Capturing {
        inner,
        fails: None,
        dies_waiting: false,
        checkpoints: Arc::clone(&checkpoints),
        releases: std::collections::VecDeque::new(),
    });
    let instance = launch(&mut engine);
    engine
        .execute_machine(ExecuteMachineRequest::new(
            operation('6'),
            instance.clone(),
            DirectCommand::new("/usr/local/bin/node", ["--version"]).expect("command"),
            ExecutionLimits::new(30_000, 16 * 1024 * 1024).expect("limits"),
        ))
        .expect_err("the command took the machine down");
    assert_eq!(engine.release_machine(&instance), Ok(MachineRelease::Kept));

    engine
        .launch_machine(LaunchMachineRequest::new(
            operation('8'),
            instance,
            OciImage::parse("node:22").expect("image"),
            MachineShape::new(1, 1_024, 8_192).expect("shape"),
        ))
        .expect("the identity is taken again");
}

/// The stop a host sends for the destroy of an Instance whose checkpoints it keeps. It must not
/// answer from a receipt that says the host is still owed the machine's release.
#[test]
fn a_stop_that_keeps_checkpoints_finishes_the_release_a_suspension_owes() {
    let (mut engine, calls) = capturing([Release::Unconfirmed, Release::Unconfirmed]);
    let instance = launch(&mut engine);
    engine
        .suspend_machine(&suspend(&instance, '5'))
        .expect("the capture succeeded");

    let stop = || StopMachineRequest::new(operation('7'), instance.clone()).ending_commands();
    engine.stop_machine(stop()).expect_err("still owed");
    assert_eq!(cleanups(&calls), 2);

    let stopped = engine.stop_machine(stop()).expect("released");
    assert_eq!(
        stopped.receipt().terminal_status(),
        &TerminalStatus::Suspended
    );
    assert!(stopped.receipt().cleanup().is_complete());
    assert_eq!(cleanups(&calls), 3);
    // It is the suspension that ended the Instance still, and it is asked for nothing more.
    let replayed = engine
        .suspend_machine(&suspend(&instance, '5'))
        .expect("the suspension replays");
    assert_eq!(replayed.receipt(), stopped.receipt());
    engine
        .destroy_machine(DestroyMachineRequest::new(operation('7'), instance))
        .expect("the destroy sent again once the checkpoints are gone");
    assert_eq!(cleanups(&calls), 3);
}

/// Whatever becomes of the process that asks for an owed release, the record says suspended.
#[test]
fn an_owed_destroy_that_died_leaves_the_instance_suspended() {
    let (mut engine, _calls) =
        capturing([Release::Unconfirmed, Release::Dies, Release::Unconfirmed]);
    let instance = launch(&mut engine);
    let suspended = engine
        .suspend_machine(&suspend(&instance, '5'))
        .expect("the capture succeeded");

    let died = catch_unwind(AssertUnwindSafe(|| {
        engine.destroy_machine(DestroyMachineRequest::new(operation('7'), instance.clone()))
    }));
    assert!(died.is_err());
    engine
        .destroy_machine(DestroyMachineRequest::new(operation('8'), instance.clone()))
        .expect_err("still owed");

    assert_eq!(
        engine.suspend_machine(&suspend(&instance, '5')),
        Ok(suspended)
    );
    assert_eq!(
        engine
            .list_machines()
            .expect("list")
            .iter()
            .filter(|entry| entry.instance_id() == &instance)
            .count(),
        0
    );
    engine
        .destroy_machine(DestroyMachineRequest::new(operation('9'), instance))
        .expect("released");
}

/// Nobody has to destroy a suspended Instance: the release of its record asks for what is owed.
#[test]
fn the_release_of_a_record_asks_again_for_what_its_suspension_owes() {
    let (mut engine, calls) = capturing([Release::Unconfirmed, Release::Unconfirmed]);
    let instance = launch(&mut engine);
    engine
        .suspend_machine(&suspend(&instance, '5'))
        .expect("the capture succeeded");

    assert_eq!(engine.release_machine(&instance), Ok(MachineRelease::Kept));
    assert_eq!(
        engine.release_machine(&instance),
        Ok(MachineRelease::Released)
    );
    assert_eq!(cleanups(&calls), 3);
}

/// A create of the same identity met a record in its way and was refused for good, although asking
/// the backend was all that was left to do.
#[test]
fn a_create_over_a_suspension_asks_for_what_it_owes_and_then_launches() {
    let (mut engine, calls) = capturing([Release::Unconfirmed, Release::Unconfirmed]);
    let instance = launch(&mut engine);
    let suspended = engine
        .suspend_machine(&suspend(&instance, '5'))
        .expect("the capture succeeded");

    let create = || {
        LaunchMachineRequest::new(
            operation('8'),
            instance.clone(),
            OciImage::parse("node:22").expect("image"),
            MachineShape::new(1, 1_024, 8_192).expect("shape"),
        )
    };
    assert_eq!(
        engine.launch_machine(create()).err(),
        Some(ManagedFailure::State(ManagedStateError::RecoveryRequired))
    );
    assert_eq!(
        engine.suspend_machine(&suspend(&instance, '5')),
        Ok(suspended),
        "the suspension is still what the record says"
    );
    engine.launch_machine(create()).expect("launched");
    assert_eq!(cleanups(&calls), 3);
}
