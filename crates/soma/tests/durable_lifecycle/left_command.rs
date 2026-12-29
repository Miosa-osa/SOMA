//! Commands whose caller went away.

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

use soma::{BackendFailureKind, Engine, FileCaller, ManagedFailure, MemoryStateStore};

use crate::{
    fixtures::{execute_request, instance, launch_request, operation},
    support::{Mode, TestBackend},
};

/// A command was reported unanswered while it waited behind a long one, and ran all the same once
/// that had ended, so a caller that sent it again had it run twice.
#[test]
fn a_command_whose_caller_left_while_it_waited_never_runs_and_a_started_one_runs_on() {
    let (backend, calls) = TestBackend::new(Mode::Happy);
    let (backend, gate) = backend.with_execute_gate();
    let store = MemoryStateStore::new();
    Engine::with_state_store(backend.clone(), store.clone())
        .launch_machine(launch_request(operation('1'), instance()))
        .expect("launch");
    let left = Arc::new(AtomicBool::new(false));
    let send = |digit| {
        let (backend, store, left) = (backend.clone(), store.clone(), Arc::clone(&left));
        let caller = FileCaller::new(move || left.load(Ordering::SeqCst));
        let request = execute_request(operation(digit), instance()).asked_by(Some(caller));
        thread::spawn(move || Engine::with_state_store(backend, store).execute_machine(request))
    };
    let started = send('4');
    gate.wait_until_started();
    let waiting = send('5');
    thread::sleep(Duration::from_millis(300));
    assert!(!waiting.is_finished(), "it waits while its caller does");

    left.store(true, Ordering::SeqCst);
    for _ in 0..500 {
        if waiting.is_finished() {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    assert!(waiting.is_finished(), "it waits on with nobody to answer");
    let given_up = waiting.join().expect("it ends behind the running command");
    assert_eq!(
        given_up.expect_err("nobody waits for it"),
        ManagedFailure::Backend(BackendFailureKind::MachineBusy)
    );
    assert!(!started.is_finished(), "a started command is not touched");
    gate.release();
    started.join().expect("joins").expect("the started command");

    // The same command sent again runs, once.
    Engine::with_state_store(backend, store)
        .execute_machine(execute_request(operation('5'), instance()))
        .expect("the sandbox is as it was");
    let calls = calls.lock().expect("call log poisoned").clone();
    assert_eq!(calls.iter().filter(|call| **call == "execute").count(), 2);
    assert!(!calls.contains(&"cleanup"), "{calls:?}");
}
