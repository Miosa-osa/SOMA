//! Calls from an `Ownership` resolved before a Host restart reach the restarted Host (SOMA#241).
//!
//! Because `Ownership` opens a fresh connection per call rather than holding an idle socket across
//! a backend or primed machine-host lifetime, a restarted daemon bound at the same socket path is
//! reached directly with no stale connection state.

use std::{cell::Cell, fs, os::unix::fs::symlink, path::Path};

use soma_hostd::FailureCode;

use super::*;
use crate::backend::kvm::runtime::{call_idempotent, send_once};

fn replace_link(target: &Path, link: &Path) {
    let staged = link.with_extension("next");
    let _ignored = fs::remove_file(&staged);
    symlink(target, &staged).expect("stage symlink");
    fs::rename(&staged, link).expect("replace symlink");
}

/// A machine host prepared before `soma-hostd` restarted registers cleanly against the restarted
/// daemon when a launch later claims it (ADR 0109).
#[test]
fn a_launch_registers_after_the_host_restarts_on_the_same_socket_path() {
    let first = Host::serve();
    let second = Host::serve();
    let directory = tempfile::tempdir().expect("directory");
    let socket = directory.path().join("allocator.sock");
    symlink(first.socket(), &socket).expect("initial link");

    let primed = Ownership::resolve(Some(socket.as_os_str())).expect("resolved before restart");
    replace_link(second.socket(), &socket);

    let instance = instance('8');
    primed
        .register(&instance, attempt(&instance))
        .expect("the registration reached the restarted Host");
    assert!(second.connect().is_live(&instance));
    assert!(!first.connect().is_live(&instance));
    assert!(primed.is_live(&instance));
    assert_eq!(primed.release(&instance), Ok(true));
    assert!(!second.connect().is_live(&instance));
}

/// A backend opened before a Host restart can release and query Instances after the restart
/// without hitting a permanently closed socket (SOMA#241).
#[test]
fn a_backend_releases_cleanly_after_the_host_restarts_on_the_same_socket_path() {
    let first = Host::serve();
    let second = Host::serve();
    let directory = tempfile::tempdir().expect("directory");
    let socket = directory.path().join("allocator.sock");
    symlink(first.socket(), &socket).expect("initial link");

    let backend = Ownership::resolve(Some(socket.as_os_str())).expect("resolved before restart");
    let old_instance = instance('9');
    backend
        .register(&old_instance, attempt(&old_instance))
        .expect("registered before restart");

    replace_link(second.socket(), &socket);

    assert!(
        !backend.is_live(&old_instance),
        "the restarted Host has no record of the previous daemon's instance"
    );
    assert_eq!(
        backend.release(&old_instance),
        Ok(true),
        "releasing an unknown instance on the restarted Host settles cleanly"
    );

    let new_instance = instance('a');
    backend
        .register(&new_instance, attempt(&new_instance))
        .expect("register on restarted Host");
    assert!(backend.is_live(&new_instance));
    assert_eq!(backend.release(&new_instance), Ok(true));
    assert!(!backend.is_live(&new_instance));
}

#[test]
fn idempotent_call_retries_transient_transport_failure_on_fresh_connection() {
    let host = Host::serve();
    let attempts = Cell::new(0);
    let answered = call_idempotent(host.socket(), |fresh| {
        attempts.set(attempts.get() + 1);
        if attempts.get() == 1 {
            Err(ClientError::Receive(0))
        } else {
            fresh.list(None).map(|page| page.instances.len())
        }
    });
    assert_eq!(answered, Ok(0), "the second attempt reached the Host");
    assert_eq!(attempts.get(), 2);
}

#[test]
fn a_refusal_by_the_host_is_not_made_again() {
    let host = Host::serve();
    let attempts = Cell::new(0);
    let answered: Result<(), ClientError> = call_idempotent(host.socket(), |_| {
        attempts.set(attempts.get() + 1);
        Err(ClientError::Refused(FailureCode::Unknown))
    });
    assert_eq!(answered, Err(ClientError::Refused(FailureCode::Unknown)));
    assert_eq!(attempts.get(), 1, "an answer is not a transport failure");
}

#[test]
fn a_launch_retries_an_unsent_request_on_a_fresh_connection() {
    let host = Host::serve();
    let attempts = Cell::new(0);
    let answered = send_once(host.socket(), |fresh| {
        attempts.set(attempts.get() + 1);
        if attempts.get() == 1 {
            Err(ClientError::Send(libc::EPIPE))
        } else {
            fresh.list(None).map(|page| page.instances.len())
        }
    });
    assert_eq!(
        answered,
        Ok(0),
        "an unsent launch retries once on a fresh socket"
    );
    assert_eq!(attempts.get(), 2);
}

#[test]
fn a_launch_that_may_have_reached_the_host_is_not_sent_again() {
    let host = Host::serve();
    let attempts = Cell::new(0);
    let answered: Result<(), ClientError> = send_once(host.socket(), |_| {
        attempts.set(attempts.get() + 1);
        Err(ClientError::Receive(0))
    });
    assert_eq!(answered, Err(ClientError::Receive(0)));
    assert_eq!(attempts.get(), 1);
}

/// Resolving many `Ownership` handles (as `--workers 1024` facades and prewarmed machine hosts do)
/// must not hold idle connections open against `soma-hostd`.
#[test]
fn many_resolved_ownerships_hold_zero_idle_hostd_connections() {
    let host = Host::serve();
    let handles: Vec<Ownership> = (0..128).map(|_| host.connect()).collect();

    let instance = instance('c');
    handles[0]
        .register(&instance, attempt(&instance))
        .expect("registration connects on demand");
    assert!(handles[127].is_live(&instance));
    assert!(
        handles[64]
            .release(&instance)
            .expect("release connects on demand"),
        "release completes without being blocked by idle handles"
    );
    assert!(!handles[0].is_live(&instance));
    drop(handles);
}
