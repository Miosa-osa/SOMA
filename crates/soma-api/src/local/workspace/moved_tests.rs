//! An attach that moves a volume away from a sandbox whose record may be of an unfinished restore.

use std::sync::mpsc::{Receiver, channel};

use rustix::net::{
    AddressFamily, RecvFlags, SendFlags, SocketAddrUnix, SocketType, accept, bind, listen, recv,
    send, socket,
};
use soma::{InstanceId, StateRecord, StateStore as _};
use soma_hostd::{FailureCode, Reply, Request, VolumeId, failure_code};
use soma_local::{BackendSelection, FileStateStore, LocalRuntimeConfig};

use super::LocalFacade;
use crate::{
    facade::SandboxStorage as _,
    volumes::{VolumeBody, VolumeClient, VolumeFailure, VolumeOperation},
};

/// A host daemon whose store says that `owned` belongs to whatever Instance it is asked about.
/// It says on the channel what it was asked.
fn daemon(path: &std::path::Path, owned: VolumeId) -> Receiver<&'static str> {
    let listener = socket(AddressFamily::UNIX, SocketType::SEQPACKET, None).expect("socket");
    bind(&listener, &SocketAddrUnix::new(path).expect("address")).expect("bind");
    listen(&listener, 4).expect("listen");
    let (asked, answers) = channel();
    std::thread::spawn(move || {
        while let Ok(connection) = accept(&listener) {
            let mut frame = [0; 512];
            let (_, length) = recv(&connection, &mut frame, RecvFlags::empty()).expect("read");
            let (name, reply) = match Request::decode(&frame[..length]).expect("a request") {
                Request::VolumeOwned { .. } => (
                    "owned",
                    Reply::VolumeOwned {
                        volume: owned,
                        state: 2,
                    },
                ),
                Request::VolumeAttach(frame) => (
                    "attach",
                    Reply::VolumeAttached {
                        volume: frame.volume,
                        state: 1,
                        repair: 1,
                        exit_code: 0,
                    },
                ),
                _ => ("other", Reply::Failed(failure_code(FailureCode::Protocol))),
            };
            if asked.send(name).is_err() {
                return;
            }
            send(&connection, &reply.encode(), SendFlags::empty()).expect("answered");
        }
    });
    answers
}

#[test]
fn a_volume_is_not_moved_away_from_a_sandbox_whose_restore_may_be_unfinished() {
    let root = std::env::temp_dir().join(format!("soma-moved-{}", std::process::id()));
    let _absent = std::fs::remove_dir_all(&root);
    let config = LocalRuntimeConfig::new(&root).with_backend(BackendSelection::Kvm);
    let mut facade = LocalFacade::open(config).expect("the facade opens without a machine");
    let mut attach = |byte: u8, socket: &str| {
        let volume = VolumeId::new([5; 16]).expect("volume");
        let path = root.join(socket);
        let asked = daemon(&path, VolumeId::new([byte; 16]).expect("volume"));
        facade.volumes = VolumeClient::at(Some(path));
        let body = VolumeBody {
            operation_id: "1".repeat(32),
            instance_id: "0a".repeat(16),
            volume_id: volume.hex(),
            request_fingerprint: "2".repeat(64),
            size_class_gib: 10,
            generation_id: Some("3".repeat(64)),
            tenant: Some("tenant".to_owned()),
            ..VolumeBody::default()
        };
        let answer = facade.volume(VolumeOperation::Attach, &body);
        (
            answer.map(|report| report.state),
            asked.try_iter().collect::<Vec<_>>(),
        )
    };

    // Nothing here is unfinished, so an ordinary attach asks for nothing else.
    assert_eq!(attach(5, "none"), (Ok("attached"), vec!["attach"]));

    // Its record cannot be read, so whether a restore of it is unfinished is not known.
    let record = StateRecord::from_bytes(b"not a machine record".to_vec()).expect("record");
    FileStateStore::open(root.clone())
        .expect("the same store")
        .create(&InstanceId::new("0b".repeat(16)).expect("id"), record)
        .expect("written");
    let busy = VolumeFailure::Refused(failure_code(FailureCode::VolumeBusy));
    assert_eq!(attach(5, "own"), (Err(busy), vec!["owned"]));
    // It owns another volume, so this one is not taken from it.
    assert_eq!(
        attach(6, "other"),
        (Ok("attached"), vec!["owned", "attach"])
    );
    let _ignored = std::fs::remove_dir_all(&root);
}
