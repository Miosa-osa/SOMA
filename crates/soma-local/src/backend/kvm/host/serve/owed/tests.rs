//! A destroy whose network release the broker did not confirm, sent again.

use std::{ffi::OsStr, fs, sync::mpsc, thread};

use soma::{CleanupMethod, NetworkCleanupEvidence};
use soma_jail::{ControlSocket, LedgerRecord};
use soma_netd::Reply;

use super::*;
use crate::backend::kvm::{
    Role, host,
    host::HostFailure,
    jailed::Jailed,
    lifecycle::Live,
    network::{Egress, Lease, broker},
};

/// The host left after the first answer, whatever it said of the network. The second destroy
/// found no host, held nothing, and was recorded as complete over a bundle the broker still had.
#[test]
fn a_destroy_sent_again_finds_the_host_until_the_broker_confirms_the_release() {
    let sockets = tempfile::tempdir().expect("socket directory");
    let cgroups = tempfile::tempdir().expect("cgroup root");
    let brokers = tempfile::tempdir().expect("broker directory");
    let broker_socket = brokers.path().join("broker.sock");
    let releases = broker(
        &broker_socket,
        vec![
            Reply::Released { complete: false },
            Reply::Released { complete: false },
            Reply::Released { complete: true },
        ],
    );
    let instance = InstanceId::new("0123456789abcdef0123456789abcdef").expect("instance");
    let socket = channel::socket_path(sockets.path(), &instance);
    let listener = channel::bind(&socket).expect("the host binds its name");

    let (supervisor, _far) = ControlSocket::pair().expect("pair");
    let gone = LedgerRecord {
        leaf: "soma-0123".to_owned(),
        jail_root: cgroups.path().join("soma-0123"),
        pid: None,
    };
    let jailed = Jailed::left_unproven_for_test(supervisor, cgroups.path(), gone, None);
    let mut live = Live::for_test(&instance, held::Held::Jailed(Box::new(jailed)));
    live.egress = Egress::Leased(Box::new(Lease::for_test(&broker_socket).unreleased()));

    let (left, leaving) = mpsc::channel();
    let hosted = instance.clone();
    thread::spawn(move || {
        let mut backend = KvmBackend::owned_as(Role::MachineHost, None, Some(OsStr::new("off")))
            .expect("a backend that registers nothing");
        backend.live = Some(live);
        let watch = window::Watch::start(&socket, &hosted, None);
        // Its guest ended, which is one of the ways the machine goes with nobody asking.
        let force = requests::force_for(true);
        let _released = requests::release(&mut backend, &hosted, force, &socket);
        left.send(leave(
            &listener,
            &socket,
            (&mut backend, &hosted),
            watch,
            None,
        ))
        .expect("the test is waiting");
    });

    let destroy = || host::cleanup(sockets.path(), &instance, true);
    let refused = host::inspect(sockets.path(), &instance);
    assert!(
        matches!(refused, Err(HostFailure::Refused(_))),
        "a host without a machine answers for none"
    );
    let first = destroy().expect("answered");
    let network = |asked| NetworkCleanupEvidence::uniform(asked);
    assert_eq!(first.network(), &network(CleanupDisposition::Incomplete));
    assert!(!first.is_complete());
    let second = destroy().expect("answered");
    assert_eq!(second.network(), &network(CleanupDisposition::Complete));
    assert_eq!(second.machine(), CleanupDisposition::NotOwned);
    assert_eq!(second.method(), CleanupMethod::NotApplicable);
    assert!(second.is_complete());

    assert_eq!(leaving.recv_timeout(Duration::from_secs(30)), Ok(RELEASED));
    assert_eq!(releases.join().expect("broker"), 3);
    assert_eq!(fs::read_dir(sockets.path()).expect("directory").count(), 0);
}

/// A backend whose machine is gone, and whose network the broker at `broker_socket` has already
/// answered once is not released.
fn owing(broker_socket: &Path, instance: &InstanceId) -> KvmBackend {
    let mut backend = KvmBackend::owned_as(Role::MachineHost, None, Some(OsStr::new("off")))
        .expect("a backend that registers nothing");
    let (supervisor, _far) = ControlSocket::pair().expect("pair");
    let jailed = Jailed::for_test(supervisor);
    let mut live = Live::for_test(instance, held::Held::Jailed(Box::new(jailed)));
    live.egress = Egress::Leased(Box::new(Lease::for_test(broker_socket).unreleased()));
    backend.live = Some(live);
    let _released = backend.cleanup_resident(instance, requests::force_for(true));
    assert!(backend.owes_network());
    backend
}

/// Nobody asks this host for anything: it asks the broker again by itself, and leaves once the
/// broker confirms or, when it never does, once its patience runs out.
#[test]
fn a_host_nobody_asks_settles_by_itself_or_gives_up() {
    let instance = InstanceId::new("0123456789abcdef0123456789abcdef").expect("instance");
    let often = Duration::from_millis(5);
    for (confirmed, patience) in [
        (true, Duration::from_mins(10)),
        (false, Duration::from_millis(50)),
    ] {
        let directory = tempfile::tempdir().expect("directory");
        let broker_socket = directory.path().join("broker.sock");
        let mut replies =
            vec![Reply::Released { complete: false }; if confirmed { 2 } else { 256 }];
        replies.extend(confirmed.then_some(Reply::Released { complete: true }));
        let _broker = broker(&broker_socket, replies);
        let mut backend = owing(&broker_socket, &instance);
        let socket = channel::socket_path(directory.path(), &instance);
        let listener = channel::bind(&socket).expect("the host binds its name");

        let bounds = (often, patience);
        let caller = settle_within(&listener, &socket, &mut backend, &instance, bounds);

        assert!(caller.is_none());
        assert_eq!(backend.owes_network(), !confirmed);
    }
}
