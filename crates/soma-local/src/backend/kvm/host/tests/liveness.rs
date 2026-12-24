//! Exited machine-host sockets and dead jailed workers must never report ready or `501`.

use std::{io::BufReader, os::unix::net::UnixListener, thread};

use soma::{
    BackendFailureKind, CleanupDisposition, EffectiveNetwork, MachineState, ObservationUnavailable,
    SandboxLiveness,
};

use super::{ONE, abandoned, channel, instance};
use crate::backend::kvm::{
    KvmBackend,
    held::Held,
    host::{
        self, HostFailure, Role,
        wire::{Answer, Call},
    },
    jailed::Jailed,
    lifecycle::Live,
};

#[test]
fn hosted_absent_socket_maps_to_unavailable_never_unsupported() {
    assert_eq!(
        KvmBackend::host_kind(HostFailure::Absent),
        BackendFailureKind::Unavailable,
        "an exited machine-host socket must not surface as 501 unsupported_backend"
    );
    assert_eq!(
        KvmBackend::host_kind(HostFailure::Refused(BackendFailureKind::GuestFailure)),
        BackendFailureKind::GuestFailure
    );
}

#[test]
fn inspect_and_liveness_detect_a_vanished_or_abandoned_machine_host_socket() {
    let directory = tempfile::tempdir().expect("tempdir");
    let id = instance(ONE);
    let socket = channel::socket_path(directory.path(), &id);
    let listener = UnixListener::bind(&socket).expect("bind live host socket");
    let network = EffectiveNetwork::unavailable(ObservationUnavailable::NotVerified);
    let reply_network = network.clone();
    let server = thread::spawn(move || {
        // First connection is the liveness probe (closes immediately).
        let _probe = listener.accept().expect("liveness probe");
        // Second connection is `Inspect`.
        let (mut stream, _) = listener.accept().expect("inspect call");
        let mut reader = BufReader::new(stream.try_clone().expect("clone"));
        let call = channel::read_line::<Call>(&mut reader).expect("inspect");
        assert!(matches!(call, Call::Inspect { .. }));
        channel::write_line(
            &mut stream,
            &Answer::Inspected {
                state: MachineState::Ready,
                network: reply_network,
            },
        )
        .expect("write answer");
        // Simulate an ungraceful exit leaving a stale socket file behind.
        abandoned::abandon(listener);
    });

    assert_eq!(host::liveness(directory.path(), &id), SandboxLiveness::Live);
    let (state, observed) = host::inspect(directory.path(), &id).expect("live inspect");
    assert_eq!(state, MachineState::Ready);
    assert_eq!(observed, network);
    server.join().expect("server thread");

    // Once the host exits, neither inspect nor liveness may report ready/live. The probe leaves
    // the stale name to whoever holds the directory's lock (ADR 0108).
    assert!(matches!(
        host::inspect(directory.path(), &id),
        Err(HostFailure::Absent)
    ));
    assert_eq!(
        host::liveness(directory.path(), &id),
        SandboxLiveness::Absent
    );
    assert!(socket.exists(), "a probe must not unlink a name");
}

#[test]
fn inspect_resident_refuses_a_jailed_machine_whose_worker_exited() {
    use soma_jail::ControlSocket;

    let id = instance(ONE);
    let (supervisor, _far) = ControlSocket::pair().expect("pair");
    let mut jailed = Jailed::for_test(supervisor);
    jailed.test_worker_alive = false;
    let mut backend = KvmBackend::with_role(Role::MachineHost).expect("machine host");
    backend.live = Some(Live::for_test(&id, Held::Jailed(Box::new(jailed))));

    assert_eq!(
        backend.inspect_resident(&id),
        Err(BackendFailureKind::Unavailable),
        "a dead jailed soma-vmm must never answer MachineState::Ready"
    );
    assert!(!backend.worker_alive(&id));
}

/// The host of a machine that a failed operation ended leaves by itself, and the release that this
/// failure asks for can reach it just before.
#[test]
fn a_cleanup_whose_host_leaves_without_an_answer_finds_nothing_left() {
    let directory = tempfile::tempdir().expect("tempdir");
    let id = instance(ONE);
    let socket = channel::socket_path(directory.path(), &id);
    let listener = UnixListener::bind(&socket).expect("bind live host socket");
    let server = thread::spawn(move || {
        let (stream, _) = listener.accept().expect("cleanup call");
        let call = channel::read_line::<Call>(&mut BufReader::new(&stream)).expect("cleanup");
        assert!(matches!(call, Call::Cleanup { .. }));
        std::fs::remove_file(&socket).expect("the host gives up its name");
    });
    let mut backend = KvmBackend::owned_as(
        Role::Hosted(directory.path().to_path_buf()),
        None,
        Some("off".as_ref()),
    )
    .expect("a backend");

    let evidence = backend
        .release_hosted(directory.path(), &id, true)
        .expect("nobody holds the machine any more");
    assert_eq!(evidence.machine(), CleanupDisposition::NotOwned);
    server.join().expect("server thread");
}
