//! A paused sandbox over a reboot that clears the state root (ADR 0120).

mod host;

use std::{fs, os::unix::fs::PermissionsExt as _, path::PathBuf, sync::atomic::Ordering};

use soma::{
    Engine, ManagedFailure, ManagedStateError, StateStore as _, StateStoreFailureKind,
    StopMachineRequest,
};

use self::host::{Host, operation, request};
use super::instance;

const NOT_FOUND: ManagedFailure = ManagedFailure::State(ManagedStateError::MachineNotFound);
const CONFLICT: ManagedFailure = ManagedFailure::State(ManagedStateError::OperationConflict);

#[test]
fn a_paused_sandbox_is_resumed_after_a_reboot_and_only_once() {
    let host = Host::new("kept-once");
    host.pause(host.store());
    let copies = host.copies();
    assert_eq!(copies.len(), 1);
    let mode = fs::metadata(&copies[0]).expect("copy").permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    host.reboot();

    host.resume('3').expect("the paused sandbox is resumed");
    assert_eq!(host.copies(), Vec::<PathBuf>::new());

    // The checkpoint is still published, and the resumed machine went down with the host.
    host.reboot();
    for digit in ['3', '4'] {
        assert_eq!(host.resume(digit).expect_err("resumed already"), NOT_FOUND);
    }
}

#[test]
fn a_sandbox_paused_again_after_a_reboot_outlives_the_next_one() {
    let host = Host::new("kept-again");
    host.pause(host.store());
    host.reboot();
    host.resume('3').expect("resumed");
    host.engine()
        .stop_machine(StopMachineRequest::new(operation('4'), instance()))
        .expect("paused again");
    host.reboot();
    host.resume('5').expect("resumed after the second reboot");
}

/// The host went down while the restored machine was being started, so nobody was answered.
#[test]
fn a_restore_a_reboot_cut_off_goes_on_only_as_the_same_restore() {
    let mut host = Host::new("kept-cut-off");
    host.pause(host.store());
    let (gated, gate) = host.backend.clone().with_launch_gate();
    let ungated = std::mem::replace(&mut host.backend, gated);
    let mut cut_off = host.engine();
    let running = std::thread::spawn(move || {
        cut_off
            .restore_machine(request('3'), &operation('c'))
            .is_err()
    });
    gate.wait_until_started();
    host.reboot();
    host.backend = ungated;

    assert_eq!(host.resume('4').expect_err("another restore"), CONFLICT);
    host.resume('3').expect("the same restore goes on");
    gate.release();
    assert!(running.join().expect("joined"), "it publishes nothing");
}

#[test]
fn a_build_that_does_not_know_the_copy_cannot_read_the_record() {
    let host = Host::new("kept-older");
    host.pause(host.store());
    let revision = fs::read_dir(host.state_root().join(instance().as_str()))
        .expect("listed")
        .next()
        .expect("one revision")
        .expect("entry")
        .path();
    let bytes = fs::read(revision).expect("record");
    assert!(serde_json::from_slice::<serde_json::Value>(&bytes).is_err());
}

#[test]
fn a_sandbox_an_earlier_build_paused_is_kept_from_the_next_start_on() {
    let host = Host::new("kept-earlier");
    host.pause(host.older_store());
    assert_eq!(host.copies().len(), 0);
    drop(host.store());
    host.reboot();
    host.resume('3').expect("resumed");
}

#[test]
fn a_copy_that_says_less_than_the_record_goes_before_the_next_reboot() {
    let host = Host::new("kept-stale");
    host.pause(host.store());
    let copy = host.copies().remove(0);
    let stale = fs::read(&copy).expect("copy");
    host.resume('3').expect("resumed");
    fs::write(&copy, stale).expect("a copy nobody removed");
    drop(host.store());
    host.reboot();
    assert_eq!(host.resume('4').expect_err("resumed before"), NOT_FOUND);
}

/// Where the copy cannot be removed, the restored machine could be started again later.
#[test]
fn nothing_is_resumed_while_the_copy_cannot_be_reached() {
    let host = Host::new("kept-unreachable");
    host.pause(host.store());
    let away = host.base.path().join("away");
    fs::rename(host.checkpoints(), &away).expect("the disk is away");
    assert!(host.resume('3').is_err());
    fs::rename(&away, host.checkpoints()).expect("the disk is back");
    host.resume('4').expect("the paused sandbox is still there");
}

#[test]
fn turning_it_off_hands_back_what_is_kept_also_after_a_reboot() {
    for rebooted in [false, true] {
        let mut host = Host::new("kept-off");
        host.pause(host.store());
        if rebooted {
            host.reboot();
        }
        host.keeps = false;
        drop(host.store());
        assert_eq!(host.copies(), Vec::<PathBuf>::new());
        // An earlier build can go on with it.
        Engine::with_state_store(host.backend.clone(), host.older_store())
            .restore_machine(request('3'), &operation('c'))
            .expect("resumed");
    }
}

#[test]
fn a_copy_is_only_taken_back_by_its_own_host_and_with_its_checkpoint() {
    let mut host = Host::new("kept-own");
    host.pause(host.store());
    host.reboot();
    host.machine = "another-machine";
    assert_eq!(host.resume('3').expect_err("another host"), NOT_FOUND);
    assert_eq!(host.copies().len(), 1);

    host.machine = "one-machine";
    host.published.store(false, Ordering::SeqCst);
    assert_eq!(host.resume('3').expect_err("no checkpoint"), NOT_FOUND);
    assert_eq!(host.copies(), Vec::<PathBuf>::new());
}

#[test]
fn a_damaged_or_newer_copy_is_refused_and_stays() {
    let host = Host::new("kept-damaged");
    host.pause(host.store());
    host.reboot();
    let copy = host.copies().remove(0);
    let good = fs::read_to_string(&copy).expect("copy");
    for (bytes, kind) in [
        (
            good.replace("owner", "other"),
            StateStoreFailureKind::Corrupt,
        ),
        (
            good[..good.len() - 9].to_owned(),
            StateStoreFailureKind::Corrupt,
        ),
        (
            good.replacen("record 1 ", "record 2 ", 1),
            StateStoreFailureKind::UnsupportedVersion,
        ),
    ] {
        fs::write(&copy, bytes).expect("written");
        let refused = host.store().load(&instance()).expect_err("refused");
        assert_eq!(refused.kind(), kind);
        assert!(copy.exists());
    }
}

#[test]
fn a_released_record_leaves_no_copy() {
    let host = Host::new("kept-released");
    host.pause(host.store());
    let mut store = host.store();
    let stored = store.load(&instance()).expect("load").expect("record");
    store
        .release(&instance(), stored.revision())
        .expect("released");
    assert_eq!(host.copies(), Vec::<PathBuf>::new());
    host.reboot();
    assert_eq!(host.store().load(&instance()), Ok(None));
}
