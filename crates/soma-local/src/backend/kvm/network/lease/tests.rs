use super::*;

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
fn broker(socket: &std::path::Path, replies: Vec<Reply>) -> std::thread::JoinHandle<usize> {
    use rustix::net::{
        AddressFamily, RecvFlags, SendFlags, SocketAddrUnix, SocketType, accept, bind, listen,
        recv, send, socket as open,
    };

    let listener = open(AddressFamily::UNIX, SocketType::SEQPACKET, None).expect("socket");
    bind(&listener, &SocketAddrUnix::new(socket).expect("address")).expect("bind");
    listen(&listener, 4).expect("listen");
    std::thread::spawn(move || {
        let connection = accept(&listener).expect("the lease's connection");
        let mut releases = 0;
        for reply in replies {
            let mut frame = [0_u8; 512];
            let (length, _) = recv(&connection, &mut frame, RecvFlags::empty()).expect("request");
            if matches!(
                Request::decode(&frame[..length]),
                Ok(Request::Release { .. })
            ) {
                releases += 1;
            }
            send(&connection, &reply.encode(), SendFlags::NOSIGNAL).expect("reply");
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
    let generation = CleanupGeneration::new(3).expect("generation");
    let mut lease = Lease {
        connection: BrokerClient::connect(&socket).expect("connected"),
        socket,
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
        released: false,
        settled: std::sync::Arc::default(),
    };

    assert_eq!(lease.release(), Released::Incomplete);
    assert_eq!(lease.release(), Released::Incomplete);
    assert_eq!(lease.release(), Released::Complete);
    drop(lease);
    assert_eq!(broker.join().expect("broker"), 3);
}

/// What shuts a window at its deadline must not need the lease's own connection, which belongs
/// to the thread that is running the guest's command: it asks the broker on a connection of its
/// own, and for a deny of exactly this lease's bundle.
#[test]
fn the_denier_asks_the_broker_to_deny_this_bundle_on_its_own_connection() {
    use rustix::net::{
        AddressFamily, RecvFlags, SendFlags, SocketAddrUnix, SocketType, accept, bind, listen,
        recv, send, socket as open,
    };

    let directory = tempfile::tempdir().expect("directory");
    let socket = directory.path().join("broker.sock");
    let listener = open(AddressFamily::UNIX, SocketType::SEQPACKET, None).expect("socket");
    bind(&listener, &SocketAddrUnix::new(&socket).expect("address")).expect("bind");
    listen(&listener, 4).expect("listen");
    let generation = CleanupGeneration::new(3).expect("generation");
    let bundle = BundleId::new([2; 16]).expect("bundle");
    let lease = Lease {
        connection: BrokerClient::connect(&socket).expect("connected"),
        socket,
        instance: InstanceId::new([1; 16]).expect("instance"),
        bundle,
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
        // Nothing is left to give back, so dropping the lease asks the broker for nothing.
        released: true,
        settled: std::sync::Arc::default(),
    };
    let broker = std::thread::spawn(move || {
        // The lease's own connection is accepted and never read: nothing may be sent on it.
        let _held = accept(&listener).expect("the lease's connection");
        let asking = accept(&listener).expect("the denier's connection");
        let mut frame = [0_u8; 512];
        let (length, _) = recv(&asking, &mut frame, RecvFlags::empty()).expect("request");
        let reply = Reply::EgressSet {
            bundle,
            generation,
            open: false,
            dns: false,
            changed: true,
        };
        send(&asking, &reply.encode(), SendFlags::NOSIGNAL).expect("reply");
        Request::decode(&frame[..length]).expect("a request")
    });

    let mut deny = lease.denier();
    let outcome = deny().expect("the broker confirmed the deny");

    assert!(!outcome.open && !outcome.dns && outcome.changed);
    assert!(matches!(
        broker.join().expect("broker"),
        Request::SetEgress {
            bundle: asked,
            egress: soma_netd::EgressClass::Denied,
            dns: false,
            ..
        } if asked == bundle
    ));
}
