//! A destroy sent again after a jail teardown nobody proved (SOMA#218).
//!
//! No jail can be built without root, so the case starts where a first cleanup left off: the
//! Backend holds the Instance over a jail it recorded as unproven. What is left of that jail is
//! its root directory, which the recovery removes exactly as it does a real one; a file inside
//! it stands for whatever kept the first attempt from removing it. A cgroup leaf cannot be stood
//! in for by a plain directory, so the leaf is one the first attempt already removed.

use std::{ffi::OsStr, fs, path::Path};

use soma::{BackendFailureKind, CleanupDisposition, CleanupMethod, CleanupReason, InstanceId};
use soma_jail::{ControlSocket, LedgerRecord};

use crate::backend::kvm::{
    KvmBackend, Role,
    held::Held,
    host::jail_record::{self, Asked},
    jailed::{Anchors, Jailed},
    lifecycle::{Force, Live},
    scratch_volume,
};

const INSTANCE: &str = "0123456789abcdef0123456789abcdef";

#[test]
fn a_destroy_sent_again_tries_the_teardown_again_and_releases_only_what_it_proved() {
    let cgroup_root = tempfile::tempdir().expect("cgroup root");
    let jail_roots = tempfile::tempdir().expect("jail roots");
    let record = LedgerRecord {
        leaf: "soma-0123".to_owned(),
        jail_root: jail_roots.path().join("soma-0123"),
        pid: None,
    };
    fs::create_dir(&record.jail_root).expect("jail root");
    let residue = record.jail_root.join("residue");
    fs::write(&residue, b"").expect("what keeps the jail root from being removed");

    let instance = InstanceId::new(INSTANCE).expect("instance");
    let (supervisor, _far) = ControlSocket::pair().expect("pair");
    let jailed =
        Jailed::left_unproven_for_test(supervisor, cgroup_root.path(), record.clone(), None);
    let mut backend = KvmBackend::owned_as(Role::MachineHost, None, Some(OsStr::new("off")))
        .expect("a backend that registers nothing");
    backend.live = Some(Live::for_test(&instance, Held::Jailed(Box::new(jailed))));

    // The machine answers nothing, and is not reported as one that can.
    assert!(backend.live_for(&instance).is_none());
    for _again in 0..2 {
        assert_eq!(
            backend
                .cleanup_resident(&instance, Force::Immediately)
                .map(|evidence| evidence.method()),
            Err(BackendFailureKind::CleanupFailure),
            "a jail that is still there is not a cleanup, however often it is asked for"
        );
        assert!(residue.exists(), "and nothing was claimed removed");
    }
    assert!(
        backend.live.is_some(),
        "the Instance keeps its place here, so no other launch takes it"
    );

    fs::remove_file(&residue).expect("the jail root empties");
    let evidence = backend
        .cleanup_resident(&instance, Force::Immediately)
        .expect("a teardown that is now proven");
    assert_eq!(evidence.method(), CleanupMethod::Forced);
    assert_eq!(evidence.machine(), CleanupDisposition::Complete);
    assert!(!record.jail_root.exists());

    // Only now is there nothing here, which is what a cleanup of nothing reports.
    let nothing = backend
        .cleanup_resident(&instance, Force::Immediately)
        .expect("an Instance this Backend no longer holds");
    assert_eq!(nothing.machine(), CleanupDisposition::NotOwned);
}

/// The engine refuses a stop that answers a forced end, and writes a destroy that answers a
/// graceful attempt into a record nothing can read back.
#[test]
fn a_release_names_its_method_for_the_request_that_proved_the_jail_gone() {
    // Its own, because the scratch disks of every test are in one directory.
    let instance = InstanceId::new("00112233445566778899aabbccddeeff").expect("instance");
    let cgroup_root = tempfile::tempdir().expect("cgroup root");
    let settled = |asked| {
        let (supervisor, _far) = ControlSocket::pair().expect("pair");
        let record = LedgerRecord {
            leaf: "soma-0011".to_owned(),
            jail_root: cgroup_root.path().join("gone"),
            pid: None,
        };
        Jailed::left_unproven_for_test(supervisor, cgroup_root.path(), record, asked)
    };
    let unresponsive = {
        let (supervisor, _far) = ControlSocket::pair().expect("pair");
        Jailed::for_test(supervisor)
    };
    for (jailed, reason, expected) in [
        (
            settled(Some(CleanupMethod::Graceful)),
            CleanupReason::ForcedDestroy,
            CleanupMethod::Forced,
        ),
        (
            settled(None),
            CleanupReason::GracefulStop,
            CleanupMethod::GracefulThenForced,
        ),
        (
            unresponsive,
            CleanupReason::GracefulStop,
            CleanupMethod::GracefulThenForced,
        ),
    ] {
        let mut backend = backend(Role::MachineHost);
        backend.live = Some(Live::for_test(&instance, Held::Jailed(Box::new(jailed))));
        let evidence = backend.release_for(&instance, reason).expect("released");
        assert_eq!(evidence.method(), expected, "{reason:?}");
        assert_eq!(evidence.machine(), CleanupDisposition::Complete);
    }
}

/// A backend that registers nothing with a daemon, in `role`.
fn backend(role: Role) -> KvmBackend {
    KvmBackend::owned_as(role, None, Some(OsStr::new("off"))).expect("a backend")
}

/// The socket name a killed host leaves: present, with nothing listening on it.
fn dead_name(socket: &Path) {
    use std::os::{fd::OwnedFd, unix::net};

    let listener = net::UnixListener::bind(socket).expect("a socket");
    net::UnixStream::from(OwnedFd::from(listener))
        .shutdown(std::net::Shutdown::Both)
        .expect("shut down");
}

/// A machine host does not outlive its Instance's record: it leaves when its guest ends, when
/// nobody has used the machine for long enough, and when it is killed. The destroy that comes
/// after finds no host, and has to reclaim the jail from what the host wrote down.
#[test]
fn a_destroy_that_finds_no_host_reclaims_the_jail_the_host_left_unproven() {
    // Its own, because the scratch disks of every test are in one directory.
    const INSTANCE: &str = "fedcba9876543210fedcba9876543210";
    let cgroup_root = tempfile::tempdir().expect("cgroup root");
    let jail_roots = tempfile::tempdir().expect("jail roots");
    let sockets = tempfile::tempdir().expect("socket directory");
    let record = LedgerRecord {
        leaf: "soma-0123".to_owned(),
        jail_root: jail_roots.path().join("soma-0123"),
        pid: None,
    };
    fs::create_dir(&record.jail_root).expect("jail root");
    let residue = record.jail_root.join("residue");
    fs::write(&residue, b"").expect("what keeps the jail root from being removed");
    let instance = InstanceId::new(INSTANCE).expect("instance");
    let socket = sockets.path().join(format!("{INSTANCE}.sock"));
    let written = socket.with_extension("jail");

    // The host: it wrote the jail down when it launched, and no release of its own proves the
    // jail gone, which is every way it has of leaving.
    let (supervisor, _far) = ControlSocket::pair().expect("pair");
    let jailed =
        Jailed::left_unproven_for_test(supervisor, cgroup_root.path(), record.clone(), None);
    let mut host = backend(Role::MachineHost);
    host.live = Some(Live::for_test(&instance, Held::Jailed(Box::new(jailed))));
    jail_record::note(&socket, &host, &instance).expect("the jail is written down");
    assert_eq!(
        jail_record::release(&mut host, &instance, Force::Immediately, &socket).err(),
        Some(BackendFailureKind::CleanupFailure)
    );
    assert!(written.exists(), "an unproven release keeps the record");
    // It is killed, or its guest ended, or it sat idle: either way it is gone, name and all.
    // A killed one also leaves the scratch disk its machine stood on.
    let scratch = scratch_volume::current(&instance).expect("name").path;
    fs::create_dir_all(scratch.parent().expect("parent")).expect("scratch directory");
    fs::write(&scratch, b"left by the guest").expect("scratch disk");
    drop(host);
    dead_name(&socket);

    let anchors = |cgroup_root: &Path| {
        let worker = std::env::current_exe().expect("any file stands for the worker");
        Anchors::configured_from(
            Some(cgroup_root.as_os_str()),
            Some(jail_roots.path().as_os_str()),
            Some(worker.as_os_str()),
            None,
        )
        .ok()
    };
    let mut facade = backend(Role::Hosted(sockets.path().to_path_buf()));
    for jail in [
        None,
        anchors(cgroup_root.path()),
        anchors(cgroup_root.path()),
    ] {
        facade.jail = jail;
        assert_eq!(
            facade
                .release_unserved(sockets.path(), &instance, true)
                .err(),
            Some(BackendFailureKind::CleanupFailure),
            "no host answering is not a jail proven gone"
        );
        assert!(residue.exists() && written.exists() && socket.exists());
        assert!(
            scratch.exists(),
            "its machine may still run on the scratch disk"
        );
    }
    // The next host of the same Instance is refused for the same reason, before it builds.
    assert!(!jail_record::settled(
        &socket,
        facade.jail.as_ref(),
        Asked::ToLaunch
    ));

    fs::remove_file(&residue).expect("the jail root empties");
    let evidence = facade
        .release_unserved(sockets.path(), &instance, true)
        .expect("a jail that is now proven gone");
    assert_eq!(evidence.machine(), CleanupDisposition::NotOwned);
    assert!(!record.jail_root.exists() && !written.exists());
    assert!(
        !scratch.exists(),
        "nothing of the destroyed machine is kept"
    );
    assert!(!socket.exists(), "and the dead host's name went with it");
}

/// A record cut short names another leaf, one that may not exist, and nothing there would read
/// as a jail proven gone.
#[test]
fn a_record_that_is_not_whole_proves_nothing() {
    let roots = tempfile::tempdir().expect("roots");
    let sockets = tempfile::tempdir().expect("socket directory");
    let worker = std::env::current_exe().expect("any file stands for the worker");
    let anchors = Anchors::configured_from(
        Some(roots.path().as_os_str()),
        Some(roots.path().as_os_str()),
        Some(worker.as_os_str()),
        None,
    )
    .ok();
    let socket = sockets.path().join(format!("{INSTANCE}.sock"));
    // The directory is used once first, as it is by every host that writes a record: what is
    // unreadable after that was written in this boot.
    assert!(jail_record::settled(
        &socket,
        anchors.as_ref(),
        Asked::ToRelease
    ));
    for damaged in ["soma-01", "", "../soma-0123\n"] {
        fs::write(socket.with_extension("jail"), damaged).expect("a damaged record");
        assert!(!jail_record::settled(
            &socket,
            anchors.as_ref(),
            Asked::ToRelease
        ));
        assert!(socket.with_extension("jail").exists());
    }
    fs::write(socket.with_extension("jail"), "soma-0123\n").expect("a whole record");
    assert!(jail_record::settled(
        &socket,
        anchors.as_ref(),
        Asked::ToRelease
    ));
    assert!(!socket.with_extension("jail").exists());
}
