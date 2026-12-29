//! The disk a machine its guest restarted starts again with, against a real volume store.
//!
//! The daemon serves its store on a socket and the machine is a [`Live`] with nothing behind it,
//! so these prove which disk is chosen or refused, not that a guest boots on it.

use soma::{BackendFailureKind, InstanceId};
use soma_hostd::{
    AttachFrame, DetachFrame, FailureCode, OperationId, Reply, Request, RequestFingerprint,
};
use soma_jail::ControlSocket;

use super::{Duration, Live, Path, PathBuf, VolumeState, Workspace, call, detach, owned_volume};
use crate::backend::kvm::{
    KvmBackend, Role, held::Held, jailed::Jailed, runtime::tests::host::Host,
};

const GIB: u32 = 1;

fn machine(instance: &InstanceId) -> KvmBackend {
    let (supervisor, _far) = ControlSocket::pair().expect("pair");
    let mut backend = KvmBackend::owned_as(Role::MachineHost, None, Some("off".as_ref()))
        .expect("a backend that registers nothing");
    let held = Held::Jailed(Box::new(Jailed::for_test(supervisor)));
    backend.live = Some(Live::for_test(instance, held));
    backend
}

/// Attaches a volume to `instance`, and answers what detaches it and where its file is.
pub(in crate::backend::kvm) fn attach(
    socket: &Path,
    instance: &InstanceId,
) -> (DetachFrame, PathBuf) {
    let detach = DetachFrame {
        operation: OperationId::new([2; 16]).expect("operation"),
        instance: soma_hostd::InstanceId::from_hex(instance.as_str()).expect("instance"),
        volume: soma_hostd::VolumeId::new([7; 16]).expect("volume"),
        fingerprint: RequestFingerprint::new([2; 32]).expect("fingerprint"),
    };
    let reply = call(
        socket,
        &Request::VolumeAttach(AttachFrame {
            operation: OperationId::new([1; 16]).expect("operation"),
            instance: detach.instance,
            volume: detach.volume,
            fingerprint: RequestFingerprint::new([1; 32]).expect("fingerprint"),
            size_class_gib: GIB,
            generation: soma_hostd::GenerationId::new([1; 32]).expect("generation"),
            tenant: "tenant-alpha".to_owned(),
        }),
    );
    assert!(
        matches!(reply, Ok(Reply::VolumeAttached { .. })),
        "{reply:?}"
    );
    let opened = call(
        socket,
        &Request::VolumeOpen {
            instance: detach.instance,
        },
    );
    let Ok(Reply::VolumeOpened { path, .. }) = opened else {
        panic!("{opened:?}");
    };
    // The store of these tests formats nothing, so the disk it named is made here.
    std::fs::write(&path, b"").expect("the volume's file");
    (detach, path.into())
}

/// The launch does not say which: a live attach may have given the machine its volume.
#[test]
fn a_machine_starts_again_with_the_volume_the_store_says_it_owns() {
    let host = Host::serve();
    let instance = InstanceId::new("b1".repeat(16)).expect("instance");
    let (DetachFrame { volume, .. }, path) = attach(host.socket(), &instance);
    let workspace = machine(&instance).current_workspace(&instance);

    let disk = workspace
        .attachment(&instance, GIB, Some(host.socket()))
        .expect("the volume it owns");

    assert_eq!(&disk.id, volume.as_bytes());
    assert_eq!(disk.path, path);
    assert_eq!(
        workspace.attachment(&instance, GIB, None).err(),
        Some(BackendFailureKind::Unavailable),
        "with no store to ask, nothing stands in for the volume"
    );
    let stranger = InstanceId::new("b2".repeat(16)).expect("instance");
    assert_eq!(
        workspace
            .attachment(&stranger, GIB, Some(host.socket()))
            .err(),
        Some(BackendFailureKind::ResourceConflict),
        "nor for one that belongs to another Instance"
    );
}

#[test]
fn a_detached_volume_is_not_attached_again_by_a_guest_restart() {
    let host = Host::serve();
    let instance = InstanceId::new("b3".repeat(16)).expect("instance");
    let (detach, _path) = attach(host.socket(), &instance);
    let mut backend = machine(&instance);
    let refused = Some(BackendFailureKind::ResourceConflict);

    // The guest let go of the volume, and the store's own record of it was not written.
    backend.live.as_mut().expect("live").workspace_offline = Some(detach.volume);
    let workspace = backend.current_workspace(&instance);
    assert_eq!(workspace, Workspace::Detached);
    let disk = workspace.attachment(&instance, GIB, Some(host.socket()));
    assert_eq!(disk.err(), refused);

    // The store says detached, whatever this process believes.
    let detached = call(host.socket(), &Request::VolumeDetach(detach));
    assert!(matches!(detached, Ok(Reply::VolumeDetached { .. })));
    let disk = Workspace::Durable.attachment(&instance, GIB, Some(host.socket()));
    assert_eq!(disk.err(), refused);
    let owned = call(
        host.socket(),
        &Request::VolumeOwned {
            instance: detach.instance,
        },
    );
    assert!(
        matches!(owned, Ok(Reply::VolumeOwned { state, .. })
            if state == soma_hostd::volume::VolumeState::Detached.code()),
        "and the refusal left it detached"
    );
}

/// The first detach was refused as busy although the machine had let go, and so was its repeat.
#[test]
fn a_detach_that_another_attach_overtook_is_done() {
    let host = Host::serve();
    let instance = InstanceId::new("b6".repeat(16)).expect("instance");
    let (frame, _path) = attach(host.socket(), &instance);
    let mut backend = machine(&instance);
    let live = backend.live.as_mut().expect("live");
    let next = InstanceId::new("b7".repeat(16)).expect("instance");
    let (taken, _path) = attach(host.socket(), &next);
    assert_eq!(taken.volume, frame.volume);
    let busy = Ok(Reply::Failed(FailureCode::VolumeBusy as u16));

    let refused = detach(live, host.socket(), frame);
    assert_eq!(refused, busy, "nothing says that this machine let go of it");

    live.workspace_offline = Some(frame.volume);
    let done = Ok(Reply::VolumeDetached {
        volume: frame.volume,
        state: VolumeState::Detached.code(),
    });
    assert_eq!(detach(live, host.socket(), frame), done);
    assert_eq!(detach(live, host.socket(), frame), done, "and a repeat");
    let owned = call(
        host.socket(),
        &Request::VolumeOwned {
            instance: taken.instance,
        },
    );
    assert_eq!(
        owned,
        Ok(Reply::VolumeOwned {
            volume: frame.volume,
            state: VolumeState::Attached.code(),
        }),
        "the volume stays with the Instance that took it"
    );
}

/// Listens as the daemon does, answers `replies`, one connection and `thought` each, and then
/// takes one more request that it never answers. It gives up after [`SILENCE`], so a caller with no limit fails
/// its test and does not hang it.
pub(in crate::backend::kvm) fn falls_silent(socket: &Path, replies: Vec<Reply>, thought: Duration) {
    use rustix::net::{
        AddressFamily, RecvFlags, SendFlags, SocketAddrUnix, SocketType, accept, bind, listen,
        recv, send, socket as open,
    };

    let listener = open(AddressFamily::UNIX, SocketType::SEQPACKET, None).expect("socket");
    bind(&listener, &SocketAddrUnix::new(socket).expect("address")).expect("bind");
    listen(&listener, 4).expect("listen");
    std::thread::spawn(move || {
        for reply in replies {
            let connection = accept(&listener).expect("a request");
            recv(&connection, &mut [0_u8; 512], RecvFlags::empty()).expect("read");
            std::thread::sleep(thought);
            send(&connection, &reply.encode(), SendFlags::empty()).expect("answered");
        }
        let _unanswered = accept(&listener);
        std::thread::sleep(SILENCE);
    });
}

const SILENCE: Duration = Duration::from_secs(10);
const THOUGHT: Duration = Duration::from_secs(2);

/// The thread that waits for the store is the only one that answers for the Instance.
#[test]
fn a_store_that_stops_answering_does_not_hold_the_host() {
    let instance = InstanceId::new("b4".repeat(16)).expect("instance");
    let owned = Reply::VolumeOwned {
        volume: soma_hostd::VolumeId::new([7; 16]).expect("volume"),
        state: VolumeState::Attached.code(),
    };
    let limit = Duration::from_secs(3);
    // Silent at the first question, and then at the second, which has only what the first left.
    for replies in [vec![], vec![owned]] {
        let directory = tempfile::tempdir().expect("directory");
        let socket = directory.path().join("hostd.sock");
        falls_silent(&socket, replies, THOUGHT);
        let started = std::time::Instant::now();

        let disk = owned_volume(&instance, GIB, &socket, limit);

        assert_eq!(disk.err(), Some(BackendFailureKind::Unavailable));
        assert!(started.elapsed() < limit + THOUGHT, "one limit holds both");
    }
}

/// The store lets a request wait for another one's check for less time than a restart has, and a
/// machine whose volume was only being checked was lost.
#[test]
fn a_busy_volume_is_asked_for_again_until_the_limit() {
    let instance = InstanceId::new("b5".repeat(16)).expect("instance");
    let volume = soma_hostd::VolumeId::new([7; 16]).expect("volume");
    let busy = Reply::Failed(FailureCode::VolumeBusy as u16);
    let owned = Reply::VolumeOwned {
        volume,
        state: VolumeState::Attached.code(),
    };
    let opened = Reply::VolumeOpened {
        volume,
        size_class_gib: GIB,
        path: "/volume".to_owned(),
        repair: 0,
        exit_code: 0,
    };
    let directory = tempfile::tempdir().expect("directory");
    let ask = |name: &str, replies, limit| {
        let socket = directory.path().join(name);
        falls_silent(&socket, replies, Duration::ZERO);
        owned_volume(&instance, GIB, &socket, limit)
    };

    let replies = vec![busy.clone(), owned, busy.clone(), opened];
    let disk = ask("ends.sock", replies, SILENCE).expect("the volume, once it is free");
    assert_eq!(&disk.id, volume.as_bytes());

    let disk = ask("stays.sock", vec![busy; 9], Duration::from_millis(1500));
    assert_eq!(disk.err(), Some(BackendFailureKind::ResourceConflict));
}
