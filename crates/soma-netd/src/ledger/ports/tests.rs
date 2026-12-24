use std::net::Ipv4Addr;

use soma::{HostBind, HostPort, PortPublication, TransportProtocol};

use crate::{BundleId, EgressClass, Ledger, NetworkIntent, ledger::test_record};

fn publication(address: [u8; 4], port: u16, protocol: TransportProtocol) -> PortPublication {
    let bind = HostBind::ipv4(Ipv4Addr::from(address)).expect("bind");
    PortPublication::new(bind, HostPort::from_u16(port), 80, protocol).expect("publication")
}

/// An assignment with its own bundle that publishes `port` on loopback over TCP.
fn publishing(id: u8, port: u16) -> crate::AssignmentRecord {
    let mut record = test_record(id, 33);
    record.bundle = BundleId::new([id; 16]).expect("id");
    record.intent = NetworkIntent::new(
        EgressClass::PublicInternet,
        vec![Ipv4Addr::new(1, 1, 1, 1)],
        vec![publication([127, 0, 0, 1], port, TransportProtocol::Tcp)],
        record.profile,
    )
    .expect("intent");
    record.intent_digest = record.intent.digest();
    record
}

/// A broker built before ports were recorded left a publishing assignment with no port record.
/// Its translation is as live as any other, and its port is known when the publication named
/// it, so the ledger answers for it, and only for the endpoint that translation matches.
#[test]
fn an_assignment_with_no_port_record_is_answered_from_the_ports_it_named() {
    let dir = tempfile::tempdir().expect("tempdir");
    let earlier = publishing(4, 8080);
    Ledger::open(dir.path())
        .expect("the previous process")
        .record_assignment(&earlier)
        .expect("recorded");

    // Another named one port and left one to the kernel: only the first is known.
    let mut mixed = publishing(7, 7070);
    let automatic = PortPublication::new(
        HostBind::loopback_v4(),
        HostPort::Automatic,
        81,
        TransportProtocol::Tcp,
    )
    .expect("publication");
    let named = mixed.intent.publications()[0].clone();
    mixed.intent = NetworkIntent::new(
        mixed.intent.egress(),
        vec![Ipv4Addr::new(1, 1, 1, 1)],
        vec![automatic, named],
        mixed.profile,
    )
    .expect("intent");
    mixed.intent_digest = mixed.intent.digest();
    Ledger::open(dir.path())
        .expect("the previous process")
        .record_assignment(&mixed)
        .expect("recorded");

    let ledger = Ledger::open(dir.path()).expect("ledger");
    // A claim of this process that has recorded its assignment and not yet reserved.
    let unreserved = publishing(5, 9090);
    ledger.record_assignment(&unreserved).expect("recorded");
    let own = (BundleId::new([6; 16]).expect("id"), earlier.generation);
    let asks = |address: [u8; 4], port: u16, protocol| {
        let publication = publication(address, port, protocol);
        ledger.translates(own, &publication, port).expect("read")
    };
    let tcp = TransportProtocol::Tcp;

    assert!(asks([127, 0, 0, 1], 8080, tcp));
    assert!(
        asks([0, 0, 0, 0], 8080, tcp),
        "the wildcard takes that port"
    );
    assert!(
        !asks([127, 0, 0, 2], 8080, tcp),
        "another address of the port is another endpoint: no translation of the first matches it"
    );
    assert!(!asks([127, 0, 0, 1], 8080, TransportProtocol::Udp));
    assert!(!asks([127, 0, 0, 1], 8081, tcp));
    assert!(asks([127, 0, 0, 1], 7070, tcp));
    assert!(
        ledger.resolved_ports(&mixed).is_err(),
        "a start cannot bind it"
    );
    assert!(
        !asks([127, 0, 0, 1], 9090, tcp),
        "an assignment of this process with no port record has reserved nothing"
    );
    let itself = (earlier.bundle, earlier.generation);
    let same = publication([127, 0, 0, 1], 8080, tcp);
    assert_eq!(ledger.translates(itself, &same, 8080), Ok(false));
    assert_eq!(ledger.resolved_ports(&earlier), Ok(vec![8080]));

    ledger
        .record_release(earlier.bundle, earlier.generation)
        .expect("released");
    assert!(!asks([127, 0, 0, 1], 8080, tcp));
}
