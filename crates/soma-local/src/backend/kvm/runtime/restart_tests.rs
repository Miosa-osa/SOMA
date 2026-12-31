//! Calls from an `Ownership` resolved before a Host restart reach the restarted Host (SOMA#241).
//!
//! Because `Ownership` opens a fresh connection per call rather than holding an idle socket across
//! a backend or primed machine-host lifetime, a restarted daemon bound at the same socket path is
//! reached directly with no stale connection state.

use std::{fs, os::unix::fs::symlink, path::Path};

use super::*;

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
