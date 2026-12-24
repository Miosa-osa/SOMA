use soma_netd::{BundleId, CleanupGeneration};

use super::*;

/// A claim whose frame path never arrived still took a bundle, which nothing else names. It is lost
/// when this process has no descriptor left for it, or with a reply that is lost.
#[test]
fn a_claim_that_no_machine_can_use_is_given_back() {
    for (cut_short, lost_replies) in [(false, 0), (true, 0), (false, 1)] {
        let (claims, released) = claim_unusable(cut_short, lost_replies);
        assert_eq!(claims, lost_replies + 1);
        assert_eq!(released, Ok(release_of_the_unusable()));
    }
}

fn release_of_the_unusable() -> Request {
    Request::Release {
        bundle: BundleId::new([2; 16]).expect("bundle"),
        generation: CleanupGeneration::new(3).expect("generation"),
    }
}

/// Claims from a broker that ends the first `lost_replies` connections instead of answering, and
/// then answers without a usable TAP: none was sent, or its control message is cut short.
/// Answers how often the claim was asked for and what was asked after it.
fn claim_unusable(
    cut_short: bool,
    lost_replies: usize,
) -> (usize, Result<Request, soma_netd::Error>) {
    use rustix::net::{
        AddressFamily, RecvFlags, SendAncillaryBuffer, SendAncillaryMessage, SendFlags,
        SocketAddrUnix, SocketType, accept, bind, listen, recv, send, sendmsg, socket as open,
    };

    let directory = tempfile::tempdir().expect("directory");
    let socket = directory.path().join("broker.sock");
    let listener = open(AddressFamily::UNIX, SocketType::SEQPACKET, None).expect("socket");
    bind(&listener, &SocketAddrUnix::new(&socket).expect("address")).expect("bind");
    listen(&listener, 4).expect("listen");
    let Request::Release { bundle, generation } = release_of_the_unusable() else {
        unreachable!("a release");
    };
    let broker = std::thread::spawn(move || {
        let mut frame = [0_u8; 512];
        let mut asked = Vec::new();
        let connection = loop {
            let connection = accept(&listener).expect("a connection");
            let (length, _) = recv(&connection, &mut frame, RecvFlags::empty()).expect("claim");
            asked.push(Request::decode(&frame[..length]).expect("decodes"));
            if asked.len() > lost_replies {
                break connection;
            }
        };
        assert!(asked.iter().all(|claim| *claim == asked[0]));
        if cut_short {
            let header = soma_netd::TransferHeader {
                bundle,
                generation,
                intent: soma_netd::IntentDigest([0; 32]),
            };
            // More than the client has room for, which the kernel reports as it does a process
            // that is out of descriptors.
            let fds = [std::os::fd::AsFd::as_fd(&listener); 40];
            let mut space = [std::mem::MaybeUninit::uninit(); 256];
            let mut control = SendAncillaryBuffer::new(&mut space);
            assert!(control.push(SendAncillaryMessage::ScmRights(&fds)));
            let bytes = header.encode();
            let packet = [std::io::IoSlice::new(&bytes)];
            sendmsg(&connection, &packet, &mut control, SendFlags::NOSIGNAL).expect("header");
        }
        let claimed = Reply::Claimed {
            bundle,
            generation,
            launch: [0; 35],
            activation: soma_guest::ActivationChallenge::generate().expect("challenge"),
        };
        send(&connection, &claimed.encode(), SendFlags::NOSIGNAL).expect("reply");
        let (length, _) = recv(&connection, &mut frame, RecvFlags::empty()).expect("request");
        let released = Request::decode(&frame[..length]);
        let _gone = send(
            &connection,
            &Reply::Released { complete: true }.encode(),
            SendFlags::NOSIGNAL,
        );
        (asked.len(), released)
    });
    let intent = NetworkIntent::new(
        soma_netd::EgressClass::Denied,
        Vec::new(),
        Vec::new(),
        soma_netd::ProfileDigest([1; 32]),
    )
    .expect("intent");
    let identity = LaunchIdentity {
        instance: [1; 16],
        operation: [4; 16],
        guest_cid: 9,
    };

    let refused = Lease::claim(&socket, &intent, identity);

    assert_eq!(refused.err(), Some(BackendFailureKind::Unavailable));
    broker.join().expect("broker")
}
