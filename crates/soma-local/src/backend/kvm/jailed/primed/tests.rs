//! Socket-level unit tests for `PrimedJailed`: jail attestation enforcement, two-stage
//! `Prepare` -> `Claim` with `SCM_RIGHTS` descriptor transfer, seccomp `Seal` enforcement,
//! and clean teardown on drop.

use std::{fs::OpenOptions, io::Write as _, os::fd::AsFd as _, thread, time::Duration};

use soma::BackendFailureKind;
use soma_jail::{ControlSocket, DescriptorManifest, DescriptorRole, ProbeReport, RootView};
use soma_vmm::{
    ContractVersion, DeclaredDevices, DiskBytes, Generation, GenerationId,
    InstanceId as VmmInstanceId, MachineSpec, MemoryBytes, VcpuCount,
    control::{MAX_REQUEST_BYTES, Reply, Request},
};

use super::super::{control, primed_build};
use super::PrimedJailed;

mod pairing;

/// A worker's first packet: its attestation, then the release it was built as.
pub(in super::super) fn first_packet(report: &ProbeReport) -> String {
    let worker = soma_vmm::control::WorkerIdentity::of(&soma_version::Build::unknown());
    format!("{}{}", report.encode(), worker.encode())
}

pub(in super::super) fn valid_report() -> ProbeReport {
    ProbeReport {
        pid: 1,
        uid: 60_001,
        euid: 60_001,
        gid: 60_001,
        egid: 60_001,
        table_sealed: true,
        first_bad_slot: None,
        root: RootView {
            entries: 0,
            writable: false,
            proc_visible: false,
            sys_visible: false,
        },
    }
}

pub(in super::super) fn test_generation(volume: Option<u64>) -> Generation {
    let mut devices = DeclaredDevices::new(true, false);
    if let Some(bytes) = volume {
        devices = devices.with_volume_capacity(std::num::NonZeroU64::new(bytes).expect("nonzero"));
    }
    Generation::new(
        GenerationId::new([0x44; 32]).expect("generation"),
        MachineSpec::new(
            VcpuCount::new(2).expect("vcpus"),
            MemoryBytes::new(1 << 30).expect("mem"),
            DiskBytes::new(4096).expect("disk"),
        )
        .with_contract(ContractVersion::new(7).expect("contract")),
        devices,
    )
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut out, byte| {
            let _ = write!(out, "{byte:02x}");
            out
        })
}

pub(super) fn prepare_socket(
    supervisor: ControlSocket,
    spec: Generation,
    label: &str,
) -> Result<PrimedJailed, BackendFailureKind> {
    PrimedJailed::admit_and_prepare(
        None,
        control::Control::adopt(supervisor),
        spec,
        2,
        label.to_owned(),
        None,
    )
}

pub(in super::super) fn recv_packet(
    socket: &ControlSocket,
) -> (Request, Vec<std::os::fd::OwnedFd>) {
    let mut buf = vec![0_u8; MAX_REQUEST_BYTES];
    let (count, fds) =
        soma_supervise::receive_descriptor_packet(socket.as_fd(), &mut buf).expect("recv packet");
    let req = Request::decode(&String::from_utf8_lossy(&buf[..count])).expect("decode request");
    (req, fds)
}

fn ready_line(launch: &soma_vmm::Launch) -> String {
    format!(
        "ready operation={} instance={} generation={} milestones=Ready",
        hex(launch.operation_id().as_bytes()),
        hex(launch.instance_id().as_bytes()),
        hex(launch.generation().id().as_bytes()),
    )
}

fn temp_file(label: &str, bytes: &[u8]) -> std::fs::File {
    let path = std::env::temp_dir().join(format!(
        "soma-primed-test-{label}-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let mut file = OpenOptions::new()
        .create(true)
        .truncate(true)
        .read(true)
        .write(true)
        .open(&path)
        .expect("create temp file");
    let _ = std::fs::remove_file(&path);
    file.write_all(bytes).expect("write temp file");
    file
}

#[test]
fn primed_descriptor_manifest_excludes_all_tenant_roles() {
    let manifest = DescriptorManifest::new(primed_build::PRIMED_ROLES.to_vec())
        .expect("primed manifest is valid");
    assert_eq!(manifest.roles().len(), 5);
    assert!(manifest.slot_for(DescriptorRole::Kvm).is_some());
    assert!(manifest.slot_for(DescriptorRole::RootDisk).is_some());
    assert!(manifest.slot_for(DescriptorRole::Control).is_some());
    assert!(manifest.slot_for(DescriptorRole::OverlayHead).is_none());
    assert!(manifest.slot_for(DescriptorRole::DataVolume).is_none());
    assert!(manifest.slot_for(DescriptorRole::Tap).is_none());
    assert!(
        manifest
            .slot_for(DescriptorRole::NetworkActivation)
            .is_none()
    );
}

#[test]
fn prepare_requires_a_valid_jail_attestation_before_entering_the_pool() {
    let ok = valid_report();
    let invalid = [
        ProbeReport { pid: 42, ..ok },
        ProbeReport { uid: 0, ..ok },
        ProbeReport {
            table_sealed: false,
            first_bad_slot: Some(4),
            ..ok
        },
        ProbeReport {
            root: RootView {
                writable: true,
                ..ok.root
            },
            ..ok
        },
        ProbeReport {
            root: RootView {
                proc_visible: true,
                ..ok.root
            },
            ..ok
        },
        ProbeReport {
            root: RootView {
                sys_visible: true,
                ..ok.root
            },
            ..ok
        },
    ];
    for bad in invalid {
        let (supervisor, far) = ControlSocket::pair().expect("pair");
        let worker = thread::spawn(move || {
            let socket = ControlSocket::adopt(far);
            socket
                .send(&first_packet(&bad))
                .expect("send bad attestation");
            if let Ok(packet) = socket.receive(MAX_REQUEST_BYTES, Duration::from_millis(200)) {
                assert!(
                    matches!(Request::decode(&packet), Ok(Request::Shutdown(_))),
                    "unattested worker must never receive {packet}"
                );
            }
        });
        let err = prepare_socket(supervisor, test_generation(None), "soma-prewarm-bad").err();
        assert_eq!(err, Some(BackendFailureKind::IsolationFailure));
        worker.join().expect("worker exits");
    }
}

#[test]
fn prepare_claim_and_seal_transfers_descriptors_and_narrows_seccomp() {
    let spec = test_generation(Some(4096));
    let expected = spec.clone();
    let (supervisor, far) = ControlSocket::pair().expect("pair");
    let worker = thread::spawn(move || {
        let socket = ControlSocket::adopt(far);
        socket.send(&first_packet(&valid_report())).expect("attest");

        let (prep_req, fds) = recv_packet(&socket);
        assert!(fds.is_empty(), "prepare carries zero tenant FDs");
        assert_eq!(prep_req, Request::Prepare(expected.clone()));
        socket.send(&Reply::Prepared.encode()).expect("prepared");

        let (claim_req, fds) = recv_packet(&socket);
        assert_eq!(fds.len(), 2, "claim delivers overlay and volume FDs");
        let Request::Claim {
            launch,
            has_network,
        } = claim_req
        else {
            panic!("expected Claim");
        };
        assert!(!has_network);
        assert_eq!(launch.generation(), &expected);
        socket.send(&ready_line(&launch)).expect("ready");

        let (seal_req, seal_fds) = recv_packet(&socket);
        assert!(seal_fds.is_empty());
        assert_eq!(seal_req, Request::Seal);
        socket.send(&Reply::Sealed.encode()).expect("sealed");
    });

    let primed = prepare_socket(supervisor, spec, "soma-prewarm-ok").expect("prepare succeeds");
    let jailed = primed
        .claim_with_descriptors(
            None,
            "22222222222222222222222222222222",
            VmmInstanceId::new([0x22; 16]).expect("instance"),
            false,
            Some(temp_file("overlay", &[0_u8; 4096])),
            Some(temp_file("volume", &[0_u8; 4096])),
            None,
        )
        .expect("claim and seal succeed");
    assert!(jailed.is_usable());
    worker.join().expect("worker finishes");
}

#[test]
fn claim_fails_closed_when_worker_refuses_steady_state_seccomp_seal() {
    let spec = test_generation(None);
    let (supervisor, far) = ControlSocket::pair().expect("pair");
    let worker = thread::spawn(move || {
        let socket = ControlSocket::adopt(far);
        socket.send(&first_packet(&valid_report())).expect("attest");
        let _ = recv_packet(&socket);
        socket.send(&Reply::Prepared.encode()).expect("prepared");
        let (Request::Claim { launch, .. }, _) = recv_packet(&socket) else {
            panic!("expected claim");
        };
        socket.send(&ready_line(&launch)).expect("ready");
        let (seal_req, _) = recv_packet(&socket);
        assert_eq!(seal_req, Request::Seal);
        socket
            .send(&Reply::Rejected("the steady-state filter could not be installed").encode())
            .expect("reject seal");
    });

    let primed = prepare_socket(supervisor, spec, "soma-prewarm-noseal").expect("prepare succeeds");
    let err = primed
        .claim_with_descriptors(
            None,
            "33333333333333333333333333333333",
            VmmInstanceId::new([0x33; 16]).expect("instance"),
            false,
            Some(temp_file("noseal-overlay", &[0_u8; 4096])),
            None,
            None,
        )
        .err();
    assert_eq!(err, Some(BackendFailureKind::IsolationFailure));
    worker.join().expect("worker finishes");
}

#[test]
fn dropping_an_unclaimed_primed_worker_sends_shutdown_for_clean_teardown() {
    let spec = test_generation(None);
    let (supervisor, far) = ControlSocket::pair().expect("pair");
    let worker = thread::spawn(move || {
        let socket = ControlSocket::adopt(far);
        socket.send(&first_packet(&valid_report())).expect("attest");
        let _ = recv_packet(&socket);
        socket.send(&Reply::Prepared.encode()).expect("prepared");
        let shutdown = socket
            .receive(MAX_REQUEST_BYTES, Duration::from_secs(5))
            .expect("shutdown packet");
        assert_eq!(Request::decode(&shutdown), Ok(Request::Shutdown(0)));
    });

    let primed = prepare_socket(supervisor, spec, "soma-prewarm-drop").expect("prepare succeeds");
    drop(primed);
    worker.join().expect("worker observes clean shutdown");
}
