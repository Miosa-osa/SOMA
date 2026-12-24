//! What opening a Backend decides before any machine exists.

use std::ffi::OsStr;

use super::{KvmBackend, Role, target_for};

/// SOMA#217: a host can take the daemon's volumes without registering its launches there.
#[test]
fn the_ownership_switch_opens_a_backend_on_a_socket_nothing_serves() {
    let directory = tempfile::tempdir().expect("a temporary directory");
    let socket = || Some(directory.path().join("no-such-hostd.sock").into_os_string());
    assert!(
        KvmBackend::owned_as(Role::MachineHost, socket(), None).is_err(),
        "a configured socket owns launches, so one nothing serves refuses the Backend"
    );
    assert!(
        KvmBackend::owned_as(Role::MachineHost, socket(), Some(OsStr::new("off"))).is_ok(),
        "with the switch off the socket is never dialled for a launch"
    );
}

#[test]
fn a_per_instance_host_never_builds_an_unclaimable_spare_machine() {
    assert_eq!(target_for(&Role::Hosted("/run/soma".into())), 0);
    assert_eq!(target_for(&Role::MachineHost), 0);
}
