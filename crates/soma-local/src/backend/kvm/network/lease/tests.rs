use super::{claim::decode_launch, *};

/// The broker's reply is the launch page, so the two must carry the same values.
///
/// The reply carries the fields as fixed bytes rather than as a structure, so an offset that
/// drifted would hand the guest a plausible address belonging to no lease. Encoding what the
/// broker encodes and decoding it back is the only check that catches that.
#[test]
fn the_decoded_launch_values_are_the_ones_the_broker_encoded() {
    let expected = LaunchNetwork::new(
        9,
        3,
        [0x02, 1, 2, 3, 4, 5],
        [10, 200, 0, 6],
        30,
        [10, 200, 0, 5],
        [1, 1, 1, 1],
        0x0102_0304_0506_0708,
    )
    .expect("launch values");
    let mut bytes = [0_u8; 35];
    bytes[..4].copy_from_slice(&expected.vsock_cid().to_be_bytes());
    bytes[4..8].copy_from_slice(&expected.generation().to_be_bytes());
    bytes[8..14].copy_from_slice(&expected.mac());
    bytes[14..18].copy_from_slice(&expected.address());
    bytes[18] = expected.prefix_length();
    bytes[19..23].copy_from_slice(&expected.gateway());
    bytes[23..27].copy_from_slice(&expected.resolver());
    bytes[27..35].copy_from_slice(&expected.time_sample_nanos().to_be_bytes());

    let decoded = decode_launch(&bytes).expect("decodes");
    assert_eq!(decoded.vsock_cid(), expected.vsock_cid());
    assert_eq!(decoded.generation(), expected.generation());
    assert_eq!(decoded.mac(), expected.mac());
    assert_eq!(decoded.address(), expected.address());
    assert_eq!(decoded.prefix_length(), expected.prefix_length());
    assert_eq!(decoded.gateway(), expected.gateway());
    assert_eq!(decoded.resolver(), expected.resolver());
    assert_eq!(decoded.time_sample_nanos(), expected.time_sample_nanos());
}

/// A reply no broker could have produced must never become a launch page.
#[test]
fn launch_values_no_broker_could_have_leased_are_refused() {
    assert!(decode_launch(&[0_u8; 35]).is_none());
}

/// Answers each connection's first request with the next reply, and counts the releases asked for.
///
/// A connection it has answered stays open and is not read again, as the real broker's is while it
/// still carries out a release it answered early; a request sent there anyway is a failure.
pub(in crate::backend::kvm) fn broker(
    socket: &std::path::Path,
    replies: Vec<Reply>,
) -> std::thread::JoinHandle<usize> {
    use rustix::net::{
        AddressFamily, RecvFlags, SendFlags, SocketAddrUnix, SocketType, accept, bind, listen,
        recv, send, socket as open,
    };

    let listener = open(AddressFamily::UNIX, SocketType::SEQPACKET, None).expect("socket");
    bind(&listener, &SocketAddrUnix::new(socket).expect("address")).expect("bind");
    listen(&listener, 4).expect("listen");
    std::thread::spawn(move || {
        let mut answered = Vec::new();
        let mut releases = 0;
        for reply in replies {
            let connection = accept(&listener).expect("a connection for one request");
            let mut frame = [0_u8; 512];
            for earlier in &answered {
                assert!(
                    !recv(earlier, &mut frame, RecvFlags::DONTWAIT).is_ok_and(|(read, _)| read > 0),
                    "a request was sent where nobody reads"
                );
            }
            let (length, _) = recv(&connection, &mut frame, RecvFlags::empty()).expect("request");
            if matches!(
                Request::decode(&frame[..length]),
                Ok(Request::Release { .. })
            ) {
                releases += 1;
            }
            send(&connection, &reply.encode(), SendFlags::NOSIGNAL).expect("reply");
            answered.push(connection);
        }
        releases
    })
}

/// A release the broker did not confirm leaves the bundle claimed, so it is asked for again, and
/// only a confirmed one is final.
#[test]
fn a_release_the_broker_did_not_confirm_is_asked_for_again() {
    let directory = tempfile::tempdir().expect("directory");
    let socket = directory.path().join("broker.sock");
    let broker = broker(
        &socket,
        vec![
            Reply::Failed(1),
            Reply::Released { complete: false },
            Reply::Released { complete: true },
        ],
    );
    let mut lease = Lease::for_test(&socket).unreleased();

    assert_eq!(lease.release(), Released::Incomplete);
    assert_eq!(lease.release(), Released::Incomplete);
    assert_eq!(lease.release(), Released::Complete);
    drop(lease);
    assert_eq!(broker.join().expect("broker"), 3);
}

impl Lease {
    /// A lease on a bundle of the broker listening at `socket`, which has nothing left to give
    /// back, so dropping it asks the broker for nothing.
    pub(in crate::backend::kvm) fn for_test(socket: &std::path::Path) -> Self {
        let generation = CleanupGeneration::new(3).expect("generation");
        Self {
            connection: BrokerClient::connect(socket).expect("connected"),
            socket: socket.to_path_buf(),
            instance: InstanceId::new([1; 16]).expect("instance"),
            bundle: BundleId::new([2; 16]).expect("bundle"),
            generation,
            launch: LaunchNetwork::new(
                9,
                3,
                [0x02, 1, 2, 3, 4, 5],
                [10, 200, 0, 6],
                30,
                [10, 200, 0, 5],
                [1, 1, 1, 1],
                1,
            )
            .expect("launch values"),
            activation: PendingActivation {
                challenge: soma_guest::ActivationChallenge::generate().expect("challenge"),
                generation: generation.get(),
                intent: [0; 32],
            },
            tap: None,
            released: true,
            asked: false,
            settled: std::sync::Arc::default(),
        }
    }

    /// The same lease, with its bundle still to give back.
    pub(in crate::backend::kvm) fn unreleased(mut self) -> Self {
        self.released = false;
        self
    }
}

/// A broker that makes `changes` egress changes for one lease, each asked for on a connection of
/// its own, and answers what it was asked for. The lease's own connection is never read.
pub(in crate::backend::kvm) fn egress_broker(
    socket: &std::path::Path,
    changes: usize,
) -> std::thread::JoinHandle<Vec<soma_netd::EgressClass>> {
    use rustix::net::{
        AddressFamily, RecvFlags, SendFlags, SocketAddrUnix, SocketType, accept, bind, listen,
        recv, send, socket as open,
    };

    let listener = open(AddressFamily::UNIX, SocketType::SEQPACKET, None).expect("socket");
    bind(&listener, &SocketAddrUnix::new(socket).expect("address")).expect("bind");
    listen(&listener, 4).expect("listen");
    std::thread::spawn(move || {
        let _held = accept(&listener).expect("the lease's connection");
        let change = |_| {
            let asking = accept(&listener).expect("a connection for one change");
            let mut frame = [0_u8; 512];
            let (length, _) = recv(&asking, &mut frame, RecvFlags::empty()).expect("request");
            let Ok(Request::SetEgress {
                bundle,
                generation,
                egress,
                dns,
                ..
            }) = Request::decode(&frame[..length])
            else {
                panic!("not an egress change");
            };
            assert_eq!(bundle, BundleId::new([2; 16]).expect("bundle"));
            let reply = Reply::EgressSet {
                bundle,
                generation,
                open: egress.forwards(),
                dns,
                changed: true,
            };
            send(&asking, &reply.encode(), SendFlags::NOSIGNAL).expect("reply");
            egress
        };
        (0..changes).map(change).collect()
    })
}

/// What shuts a window at its deadline must not need the lease's own connection, which belongs
/// to the thread that is running the guest's command: it asks the broker on a connection of its
/// own, and for a deny of exactly this lease's bundle.
#[test]
fn the_denier_asks_the_broker_to_deny_this_bundle_on_its_own_connection() {
    let directory = tempfile::tempdir().expect("directory");
    let socket = directory.path().join("broker.sock");
    let broker = egress_broker(&socket, 1);
    let lease = Lease::for_test(&socket);

    let outcome = lease.denier()().expect("the broker confirmed the deny");

    assert!(!outcome.open && !outcome.dns && outcome.changed);
    assert_eq!(
        broker.join().expect("broker"),
        [soma_netd::EgressClass::Denied]
    );
}
