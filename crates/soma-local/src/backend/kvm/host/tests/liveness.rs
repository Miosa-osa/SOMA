//! Exited machine-host sockets and dead jailed workers must never report ready or `501`.

use std::{io::BufReader, os::unix::net::UnixListener, thread};

use soma::{
    BackendFailureKind, EffectiveNetwork, GenerationId, MachineState, ObservationUnavailable,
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
    network::Egress,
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
    let (state, observed) = host::inspect(directory.path(), &id)
        .ok()
        .expect("live inspect");
    assert_eq!(state, MachineState::Ready);
    assert_eq!(observed, network);
    server.join().expect("server thread");

    // Once the host exits, neither inspect nor liveness may report ready/live,
    // and any stale socket file is removed on probe.
    assert!(matches!(
        host::inspect(directory.path(), &id),
        Err(HostFailure::Absent)
    ));
    assert_eq!(
        host::liveness(directory.path(), &id),
        SandboxLiveness::Absent
    );
    assert!(!socket.exists(), "stale socket was removed");
}

#[test]
fn inspect_resident_refuses_a_jailed_machine_whose_worker_exited() {
    use soma_jail::ControlSocket;
    use soma_kvm::{MachineContract, snapshot::Digest};
    use soma_vmm::sandbox::CheckpointSource;

    let id = instance(ONE);
    let (supervisor, _far) = ControlSocket::pair().expect("pair");
    let mut jailed = Jailed::for_test(supervisor);
    jailed.test_worker_alive = false;
    let mut backend = KvmBackend::with_role(Role::MachineHost).expect("machine host");
    backend.live = Some(Live {
        instance: id.clone(),
        held: Held::Jailed(Box::new(jailed)),
        workspace_offline: false,
        paused: false,
        generation: GenerationId::new(format!("sha256:{}", "3".repeat(64))).expect("gen"),
        checkpoint_source: CheckpointSource {
            instance_id: [2; 16],
            candidate_id: [3; 32],
            root_digest: Digest::from_bytes([4; 32]),
            contract: MachineContract::V1,
            has_overlay: false,
            has_volume: false,
        },
        egress: Egress::Declined,
        network: EffectiveNetwork::unavailable(ObservationUnavailable::NotVerified),
        vcpus: 2,
        cpu_limit: 2,
        dedicated_cpu: false,
        memory_mib: 512,
        windowed: false,
    });

    assert_eq!(
        backend.inspect_resident(&id),
        Err(BackendFailureKind::Unavailable),
        "a dead jailed soma-vmm must never answer MachineState::Ready"
    );
    assert!(!backend.worker_alive(&id));
}
