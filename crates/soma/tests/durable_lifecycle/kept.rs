//! The destroy of an Instance that something was published from, on a host that keeps it then.

use soma::{
    BackendFailureKind, DestroyMachineRequest, Engine, ExecutionReceipt, FailurePhase,
    GenerationId, InspectMachineRequest, MachineName, MachineState, ManagedFailure,
    MemoryStateStore, RunFailureKind, StateStoreFailureKind, StopMachineRequest, TerminalStatus,
};

use crate::{
    fixtures::{FailingCasStore, instance, launch_request, operation},
    launching::cleanups,
    settlement::{request, stopped},
    support::{Mode, TestBackend},
};

const UNREAD: ManagedFailure = ManagedFailure::StateStore(StateStoreFailureKind::Unavailable);

fn destroy(digit: char) -> DestroyMachineRequest {
    DestroyMachineRequest::new(operation(digit), instance())
}

/// A capture takes no Instance turn, so its checkpoint can be published while the machine is
/// still being released. It was in no listing the destroy had read, and was discarded with the
/// Instance after its caller had been answered.
#[test]
fn what_is_published_before_the_release_keeps_the_instance() {
    let (backend, calls) = TestBackend::new(Mode::Happy);
    let mut engine = Engine::with_state_store(backend, MemoryStateStore::new());
    engine
        .launch_machine(launch_request(operation('1'), instance()))
        .expect("launch");

    let published = || Ok(cleanups(&calls) == 1);
    let kept = engine
        .destroy_machine_unless_kept(destroy('2'), published)
        .expect("the machine is released");

    assert_eq!(kept.receipt().terminal_status(), &TerminalStatus::Stopped);
    assert_eq!(
        kept.receipt().cleanup().method(),
        soma::CleanupMethod::Forced
    );
    assert_eq!(
        engine
            .inspect_machine(InspectMachineRequest::new(operation('3'), instance()))
            .expect("its record stays")
            .state(),
        MachineState::Stopped
    );
    assert_eq!(
        engine.destroy_machine_unless_kept(destroy('2'), published),
        Ok(kept),
        "the same destroy replays"
    );
    // Its checkpoints were discarded since, so the same destroy now ends it for good.
    let gone = engine
        .destroy_machine_unless_kept(destroy('2'), || Ok(false))
        .expect("nothing is kept");
    assert_eq!(gone.receipt().terminal_status(), &TerminalStatus::Destroyed);
    assert_eq!(cleanups(&calls), 1, "a machine is released once");
}

/// A destroy that was cut short left its record ending as a destroy. Once a checkpoint was
/// published, every later destroy was sent as a stop, which may not finish one, and was refused.
#[test]
fn an_interrupted_destroy_is_finished_when_a_checkpoint_was_published_since() {
    for (digit, plain) in [('2', false), ('3', false), ('2', true), ('3', true)] {
        // Launch publishes on the first exchange and the destroy begins on the second; the third
        // would record its end.
        let store = FailingCasStore::new([3]);
        let (backend, _) = TestBackend::new(Mode::Happy);
        let mut engine = Engine::with_state_store(backend, store);
        engine
            .launch_machine(launch_request(operation('1'), instance()))
            .expect("launch");
        if plain {
            engine.destroy_machine(destroy('2'))
        } else {
            engine.destroy_machine_unless_kept(destroy('2'), || Ok(true))
        }
        .expect_err("the destroy is left unfinished");
        assert_eq!(engine.termination_interrupted(&instance()), Ok(true));

        let kept = engine
            .destroy_machine_unless_kept(destroy(digit), || Ok(true))
            .expect("a destroy finishes it");
        assert_eq!(engine.termination_interrupted(&instance()), Ok(false));
        assert_eq!(kept.receipt().terminal_status(), &TerminalStatus::Stopped);
        engine
            .stop_machine(StopMachineRequest::new(operation('4'), instance()))
            .expect("it is a stopped Instance");
    }
}

/// A listing that fails before anything is ended refuses the destroy. One that fails after the
/// release says nothing about what was published, so the record is kept for the destroy sent again.
#[test]
fn a_listing_that_fails_never_ends_an_instance_for_good() {
    let (backend, calls) = TestBackend::new(Mode::Happy);
    let mut engine = Engine::with_state_store(backend, MemoryStateStore::new());
    engine
        .launch_machine(launch_request(operation('1'), instance()))
        .expect("launch");

    let refused = engine.destroy_machine_unless_kept(destroy('2'), || Err(UNREAD));
    assert_eq!((refused, cleanups(&calls)), (Err(UNREAD), 0));

    let broken = || match cleanups(&calls) {
        0 => Ok(false),
        _ => Err(UNREAD),
    };
    let refused = engine.destroy_machine_unless_kept(destroy('2'), broken);
    assert_eq!((refused, cleanups(&calls)), (Err(UNREAD), 1));
    for (kept, ended) in [
        (true, TerminalStatus::Stopped),
        (false, TerminalStatus::Destroyed),
    ] {
        let destroyed = engine
            .destroy_machine_unless_kept(destroy('2'), || Ok(kept))
            .expect("the listing is read");
        assert_eq!(destroyed.receipt().terminal_status(), &ended);
    }
}

/// A start whose process died left the stopped Instance launching. Its destroy was refused for as
/// long as the Instance had checkpoints, unless the same start was sent again.
#[test]
fn a_kept_instance_left_launching_over_its_stop_can_be_destroyed() {
    // The launch, the two writes of the stop and the start's own; the fifth would publish it.
    let store = FailingCasStore::new([5]);
    stopped(&store);
    let (backend, calls) = TestBackend::new(Mode::Happy);
    let mut engine = Engine::with_state_store(backend, store);
    engine
        .restore_machine(request('3'), &operation('a'))
        .expect_err("the start is left unfinished");
    let before = cleanups(&calls);

    let kept = engine
        .destroy_machine_unless_kept(destroy('5'), || Ok(true))
        .expect("what the start built is released");

    assert_eq!(kept.receipt().terminal_status(), &TerminalStatus::Stopped);
    assert_eq!(cleanups(&calls), before + 1);
    engine
        .restore_machine(request('3'), &operation('a'))
        .expect_err("the start sent again brings no machine back under the destroy");
}

/// Its repeat is what reconciles what a start staged. Once the Instance is destroyed no repeat is
/// admitted, and the volume of a start that was cut off stayed busy for good.
#[test]
fn a_destroy_that_keeps_nothing_settles_the_start_it_ends() {
    let store = FailingCasStore::new([5]);
    stopped(&store);
    let (backend, calls) = TestBackend::new(Mode::VolumeStoreAway);
    let mut engine = Engine::with_state_store(backend, store);
    engine
        .restore_machine(request('3'), &operation('a'))
        .expect_err("the start is left unfinished");
    let settles = || {
        let calls = calls.lock().expect("calls");
        calls.iter().filter(|call| **call == "settle").count()
    };

    engine
        .destroy_machine_unless_kept(destroy('5'), || Ok(true))
        .expect("it is kept");
    assert_eq!(settles(), 0, "the same start sent again still does it");

    // The store is away. Only this record can ask it again, so the destroy is not recorded.
    let away = engine
        .destroy_machine_unless_kept(destroy('5'), || Ok(false))
        .expect_err("what the start left is still on the volume");
    let ManagedFailure::Operation(away) = away else {
        panic!("a failed destroy has a receipt");
    };
    assert_eq!(
        away.kind(),
        RunFailureKind::Backend {
            phase: FailurePhase::Cleanup,
            kind: BackendFailureKind::VolumeBusy
        }
    );
    assert_eq!(settles(), 1);

    // It refuses for good now, which does not keep the sandbox.
    let gone = engine
        .destroy_machine_unless_kept(destroy('5'), || Ok(false))
        .expect("nothing is kept any more");
    assert_eq!(gone.receipt().terminal_status(), &TerminalStatus::Destroyed);
    assert_eq!(settles(), 2);
}

/// The host of a start whose process died can be alive, and a capture asks it without a turn. What
/// it published before the rollback was answered, and the Instance was recorded as destroyed.
#[test]
fn what_an_unfinished_start_publishes_before_its_rollback_keeps_the_instance() {
    let store = FailingCasStore::new([5]);
    stopped(&store);
    let (backend, calls) = TestBackend::new(Mode::Happy);
    let mut engine = Engine::with_state_store(backend, store);
    engine
        .restore_machine(request('3'), &operation('a'))
        .expect_err("the start is left unfinished");

    let kept = engine
        .destroy_machine_unless_kept(destroy('5'), || Ok(cleanups(&calls) == 1))
        .expect("what the start built is released");

    assert_eq!(kept.receipt().terminal_status(), &TerminalStatus::Stopped);
    let gone = engine
        .destroy_machine_unless_kept(destroy('5'), || Ok(false))
        .expect("nothing is kept any more");
    assert_eq!(gone.receipt().terminal_status(), &TerminalStatus::Destroyed);
}

/// An imported checkpoint has no stop its Instance was started from, so every destroy of a restore
/// that died over it was refused with a conflict for good.
#[test]
fn a_kept_instance_left_launching_over_an_imported_recovery_can_be_destroyed() {
    let generation = |digit: &str| {
        GenerationId::new(format!("sha256:{}", digit.repeat(64))).expect("generation")
    };
    let owner = MachineName::parse("tenant-a").expect("owner");
    // The import's own exchange and the restore's first; the third would publish the machine.
    let store = FailingCasStore::new([3]);
    let (backend, calls) = TestBackend::new(Mode::Happy);
    let mut engine = Engine::with_state_store(backend, store);
    engine
        .install_recovery_source(
            &instance(),
            &owner,
            &operation('a'),
            &generation("3"),
            &generation("4"),
            || Ok::<_, ()>(()),
        )
        .expect("installs")
        .expect("publishes");
    engine
        .restore_machine(request('3'), &operation('a'))
        .expect_err("the restore is left unfinished");

    // The destroy, its repeat and another destroy: each finds the same record and gets to its end.
    for digit in ['5', '5', '6'] {
        let kept = engine
            .destroy_machine_unless_kept(destroy(digit), || Ok(true))
            .expect("what the restore built is released");
        assert_eq!(kept.receipt().terminal_status(), &TerminalStatus::Stopped);
        assert_eq!(kept.receipt().operation_id(), &operation(digit));
        let json = serde_json::to_string(kept.receipt()).expect("receipt JSON");
        serde_json::from_str::<ExecutionReceipt>(&json).expect("a valid receipt");
    }
    engine
        .stop_machine(StopMachineRequest::new(operation('7'), instance()))
        .expect("a stop is answered the same way");
    assert_eq!(cleanups(&calls), 4);

    engine
        .restore_machine(request('3'), &operation('a'))
        .expect_err("the restore sent again only puts the import back");
    engine
        .restore_machine(request('8'), &operation('a'))
        .expect("the kept checkpoint is restored by another");
}

/// A create that takes the identity of an ended machine and dies has no earlier record to put
/// back, and its destroy forgot the checkpoints that machine had published.
#[test]
fn a_kept_instance_left_launching_by_a_create_can_be_destroyed_and_created_again() {
    let store = FailingCasStore::new([1]);
    let (backend, calls) = TestBackend::new(Mode::Happy);
    let mut engine = Engine::with_state_store(backend, store);
    engine
        .launch_machine(launch_request(operation('1'), instance()))
        .expect_err("the create is left unfinished");

    for digit in ['5', '5', '6'] {
        let kept = engine
            .destroy_machine_unless_kept(destroy(digit), || Ok(true))
            .expect("what the create built is released");
        assert_eq!(kept.receipt().terminal_status(), &TerminalStatus::Stopped);
        assert_eq!(kept.receipt().operation_id(), &operation(digit));
    }
    assert_eq!(cleanups(&calls), 1, "a machine is released once");
    engine
        .launch_machine(launch_request(operation('1'), instance()))
        .expect_err("the create sent again brings no machine back under the destroy");
    engine
        .launch_machine(launch_request(operation('7'), instance()))
        .expect("another create takes the identity");
}
