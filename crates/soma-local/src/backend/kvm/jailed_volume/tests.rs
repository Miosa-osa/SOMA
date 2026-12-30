//! What a launch from a checkpoint fails with when the volume store refuses it its disk.

use std::{ffi::OsStr, fs::OpenOptions, path::Path, time::Duration};

use super::*;
use rustix::net::{
    AddressFamily, RecvFlags, SendFlags, SocketAddrUnix, SocketType, accept, bind, listen, recv,
    send, socket as open_socket,
};

use crate::backend::kvm::{
    KvmBackend, Role,
    held::Held,
    jailed::Jailed,
    lifecycle::{
        Force, Live,
        workspace::restart_tests::{attach, falls_silent},
    },
    runtime::tests::host::Host,
};

fn checkpoint() -> CheckpointVolumeRequest {
    let id = |byte| soma_hostd::InstanceId::new([byte; 16]).expect("instance");
    CheckpointVolumeRequest {
        source: id(1),
        destination: id(2),
        checkpoint: soma_hostd::OperationId::new([3; 16]).expect("operation"),
        generation: soma_hostd::GenerationId::new([4; 32]).expect("generation"),
        digest: soma_hostd::RequestFingerprint::new([5; 32]).expect("digest"),
    }
}

/// A store whose clones succeed; the volumes it was told to destroy arrive on the channel.
fn cloning_store(socket: &Path, bound: bool) -> std::sync::mpsc::Receiver<VolumeId> {
    let listener = open_socket(AddressFamily::UNIX, SocketType::SEQPACKET, None).expect("socket");
    bind(&listener, &SocketAddrUnix::new(socket).expect("address")).expect("bind");
    listen(&listener, 4).expect("listen");
    let (told, destroyed) = std::sync::mpsc::channel();
    let volume = VolumeId::of_fork(checkpoint().destination).expect("volume");
    std::thread::spawn(move || {
        while let Ok(connection) = accept(&listener) {
            let mut frame = [0_u8; 512];
            let (read, _) = recv(&connection, &mut frame, RecvFlags::empty()).expect("read");
            let reply = match Request::decode(&frame[..read]).expect("request") {
                Request::VolumeOwned { .. } if bound => Reply::VolumeOwned {
                    volume,
                    state: VolumeState::Attached.code(),
                },
                Request::VolumeCloneCheckpoint(_) => Reply::VolumeOpened {
                    volume,
                    size_class_gib: 1,
                    repair: 0,
                    exit_code: 0,
                    path: "/volume.img".to_owned(),
                },
                Request::VolumeDestroy(frame) => {
                    let _ended = told.send(frame.volume);
                    Reply::VolumeDestroyed {
                        volume,
                        state: VolumeState::Deleting.code(),
                    }
                }
                _ => Reply::Failed(FailureCode::VolumeMissing as u16),
            };
            send(&connection, &reply.encode(), SendFlags::empty()).expect("answered");
        }
    });
    destroyed
}

/// A fork that failed after its copy left a customer's files on the host under no name, also when
/// the machine had been Ready: one that cannot be given its shape is released before the answer.
#[test]
fn a_fork_that_fails_takes_back_the_copy_it_made_and_no_other() {
    let instance = soma::InstanceId::new("5".repeat(32)).expect("instance");
    let directory = tempfile::tempdir().expect("directory");
    let clone = Request::VolumeCloneCheckpoint(checkpoint());
    let made = VolumeId::of_fork(checkpoint().destination).expect("volume");
    // Whether the machine became Ready, and then whether its launch was answered.
    for (name, bound, ready, expected) in [
        ("failed", false, None, vec![made]),
        ("released unanswered", false, Some(false), vec![made]),
        ("answered", false, Some(true), vec![]),
        ("made before", true, None, vec![]),
        ("made before, unanswered", true, Some(false), vec![]),
    ] {
        let socket = directory.path().join(name);
        let destroyed = cloning_store(&socket, bound);
        let mut workspace = copied_workspace(socket, &clone, None, 1).expect("a copy");
        if let Some(answered) = ready {
            workspace.publish().expect("published");
            let (supervisor, _far) = soma_jail::ControlSocket::pair().expect("pair");
            let mut jailed = Jailed::for_test(supervisor);
            jailed.hold_clone(workspace.take_clone());
            drop(workspace);
            assert_eq!(destroyed.try_iter().next(), None, "{name}: it runs");
            let mut backend =
                KvmBackend::owned_as(Role::MachineHost, None, Some(OsStr::new("off")))
                    .expect("a backend that registers nothing");
            backend.live = Some(Live::for_test(&instance, Held::Jailed(Box::new(jailed))));
            if answered {
                backend.launch_answered();
            }
            let released = backend.cleanup_resident(&instance, Force::Immediately);
            released.expect("released");
        } else {
            drop(workspace);
        }
        assert_eq!(destroyed.try_iter().collect::<Vec<_>>(), expected, "{name}");
    }
}

/// A clone and a restore that the store refuses for want of room, or because it is busy, were
/// answered as a host that can never serve them.
#[test]
fn a_copy_the_store_refuses_says_whether_the_host_is_full_or_busy() {
    let checkpoint = checkpoint();
    let restore = WorkspaceRestoreRequest {
        checkpoint,
        operation: soma_hostd::OperationId::new([6; 16]).expect("operation"),
        volume: VolumeId::new([7; 16]).expect("volume"),
    };
    let directory = tempfile::tempdir().expect("directory");
    for (code, kind) in [
        (FailureCode::Capacity, BackendFailureKind::CapacityExhausted),
        (FailureCode::VolumeBusy, BackendFailureKind::VolumeBusy),
        (FailureCode::Ledger, BackendFailureKind::Unavailable),
    ] {
        let socket = directory.path().join(format!("{}.sock", code as u16));
        // A clone first asks whether its destination owns a volume, so it is two requests.
        falls_silent(&socket, vec![Reply::Failed(code as u16); 3], Duration::ZERO);
        let clone = Request::VolumeCloneCheckpoint(checkpoint);
        let cloned = copied_workspace(socket.clone(), &clone, None, 1);
        assert_eq!(cloned.err(), Some(kind));
        let stage = Request::WorkspaceRestoreStage(restore);
        let staged = copied_workspace(socket, &stage, Some(restore), 1);
        assert_eq!(staged.err(), Some(kind));
    }
}

/// A destroy asks again after `VolumeBusy` and ends the sandbox after anything else, so an answer
/// that cannot change must not read as one that can, nor one that can as final.
#[test]
fn a_restore_is_settled_only_by_a_store_that_says_so_and_asked_again_while_it_may_yet() {
    let instance = soma::InstanceId::new("1".repeat(32)).expect("instance");
    let operation = soma::OperationId::new("2".repeat(32)).expect("operation");
    let directory = tempfile::tempdir().expect("directory");
    let (again, last) = (
        BackendFailureKind::VolumeBusy,
        BackendFailureKind::Unavailable,
    );
    for (name, reply, answer) in [
        (
            "old",
            Reply::Failed(FailureCode::Protocol as u16),
            Err(last),
        ),
        (
            "moved",
            Reply::Failed(FailureCode::Conflict as u16),
            Err(last),
        ),
        (
            "busy",
            Reply::Failed(FailureCode::VolumeBusy as u16),
            Err(again),
        ),
        (
            "off",
            Reply::Failed(FailureCode::VolumeEncryption as u16),
            Err(again),
        ),
        (
            "unwritten",
            Reply::Failed(FailureCode::Ledger as u16),
            Err(again),
        ),
        ("new", Reply::Released { complete: true }, Ok(())),
    ] {
        let socket = directory.path().join(name);
        falls_silent(&socket, vec![reply], Duration::ZERO);
        assert_eq!(revert::settle_at(&socket, &instance, &operation), answer);
    }
    let nobody = directory.path().join("nobody");
    assert_eq!(
        revert::settle_at(&nobody, &instance, &operation),
        Err(again)
    );
}

/// The store hands out a path, and the machine takes the lock that proves it uses the disk only
/// later. An attach in between moved the volume, and the first machine ran on the other's disk.
#[test]
fn a_machine_does_not_start_on_a_volume_another_instance_attached_meanwhile() {
    let host = Host::serve();
    let first = soma::InstanceId::new("c1".repeat(16)).expect("instance");
    let (detach, path) = attach(host.socket(), &first);
    let capacity = NonZeroU64::new(1 << 30).expect("capacity");
    let sized = OpenOptions::new().write(true).open(&path).expect("disk");
    sized.set_len(capacity.get()).expect("sized");
    drop(sized);
    let volume = soma::VolumeAttachment::new(*detach.volume.as_bytes(), path);
    let open = |instance| open_owned(Some(host.socket()), instance, &volume, capacity);

    drop(open(detach.instance).expect("its own volume"));
    let second = soma_hostd::InstanceId::new([0xc2; 16]).expect("instance");
    let taken = HostClient::connect(host.socket())
        .and_then(|client| {
            client.call(&Request::VolumeAttach(soma_hostd::AttachFrame {
                operation: soma_hostd::OperationId::new([3; 16]).expect("operation"),
                instance: second,
                volume: detach.volume,
                fingerprint: soma_hostd::RequestFingerprint::new([3; 32]).expect("fingerprint"),
                size_class_gib: 1,
                generation: soma_hostd::GenerationId::new([1; 32]).expect("generation"),
                tenant: "tenant-alpha".to_owned(),
            }))
        })
        .expect("answered");
    assert!(
        matches!(taken, Reply::VolumeAttached { .. }),
        "no machine holds it yet: {taken:?}"
    );

    assert_eq!(
        open(detach.instance).err(),
        Some(BackendFailureKind::ResourceConflict)
    );
    open(second).expect("and the refused start left the disk to its owner");
}

/// The store was asked once, so a start that met its restart failed although nothing was wrong.
#[test]
fn a_start_waits_for_a_store_that_is_being_restarted() {
    let directory = tempfile::tempdir().expect("directory");
    let path = directory.path().join("volume.img");
    let capacity = NonZeroU64::new(4096).expect("capacity");
    std::fs::write(&path, [0; 4096]).expect("disk");
    let volume = VolumeId::new([7; 16]).expect("volume");
    let instance = soma_hostd::InstanceId::new([1; 16]).expect("instance");
    let owned = Reply::VolumeOwned {
        volume,
        state: VolumeState::Attached.code(),
    };
    let socket = directory.path().join("store.sock");
    let back = socket.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        falls_silent(&back, vec![owned], Duration::ZERO);
    });

    let disk = soma::VolumeAttachment::new(*volume.as_bytes(), path);
    open_owned(Some(&socket), instance, &disk, capacity).expect("its own volume");
}
