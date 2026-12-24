//! Published endpoints a start could not bind again: starved of a socket, or held elsewhere.

use soma::{HostPort, PortPublication};

use super::{
    left_by_a_previous_process, no_socket, publishing, record, slot_of, startup, state, take,
};
use crate::{
    AssignmentRecord, BundleId, Error, Ledger, NetworkIntent, PeerIdentity, Reply,
    daemon::{claim::claim, endpoints::Endpoints},
    error_code,
    recover::rebind_publications,
    seqpacket_pair,
};

#[test]
fn no_port_is_published_while_a_live_translation_has_no_owner() {
    let root = tempfile::tempdir().expect("state");
    let mut state = state(root.path());
    // The kernel gives the daemon's own claims no socket for the whole test.
    state.reserve = no_socket;
    let ledger = state.broker.ledger();
    let (published, publication) = publishing();
    let slot = slot_of(&published);
    let port = left_by_a_previous_process(&state, &published);

    // No socket to bind it with: the port is free and the translation is live.
    let rebound = rebind_publications(ledger, &no_socket).expect("ledger");
    assert!(rebound.held.is_empty() && rebound.contested.is_empty());
    assert_eq!(rebound.starved.iter().copied().collect::<Vec<_>>(), [slot]);
    let mut endpoints = Endpoints::from(rebound);
    assert_eq!(
        endpoints.admit_publishing(ledger, &no_socket),
        Err(Error::InvalidState("published endpoints unowned"))
    );

    // The daemon refuses the claim itself, before it takes a bundle, for as long as the
    // kernel gives it no socket.
    *state.recovered() = endpoints;
    let (connection, _peer_end) = seqpacket_pair().expect("pair");
    let mut other = record(9, 44);
    other.instance = crate::InstanceId::new([8; 16]).expect("id");
    let request = (other.instance, other.operation, 44, &published.intent);
    assert_eq!(
        claim(&state, &connection, PeerIdentity::new(7, 0, 1), request),
        Reply::Failed(error_code(&Error::InvalidState(
            "published endpoints unowned"
        )))
    );

    // Once a socket can be had the endpoint is bound, and publishing is admitted again.
    state
        .recovered()
        .admit_publishing(ledger, &take)
        .expect("bound again");
    assert_eq!(
        take(&publication, port).map(|_| ()),
        Err(Error::PortUnavailable)
    );

    // A released bundle has no translation left to own.
    let mut gone = Endpoints::from(rebind_publications(ledger, &no_socket).expect("ledger"));
    ledger.record_release(slot.0, slot.1).expect("released");
    assert_eq!(gone.admit_publishing(ledger, &no_socket), Ok(()));
}

/// The port of a live translation is held by something else while the broker starts, and that
/// holder then lets go. The translation still delivers to the first bundle's guest, so the
/// port must reach no other claim, and the broker must own it again.
#[test]
fn a_port_held_elsewhere_at_the_start_is_never_given_to_another_claim() {
    let root = tempfile::tempdir().expect("state");
    let state = state(root.path());
    let ledger = state.broker.ledger();
    let (published, publication) = publishing();
    let slot = slot_of(&published);
    let port = left_by_a_previous_process(&state, &published);

    // The start cannot bind the endpoint. It is not starved, so publishing is not refused.
    let elsewhere = take(&publication, port).expect("held elsewhere");
    *state.recovered() = startup::rebind(&state.broker);
    let admit = || state.recovered().admit_publishing(ledger, &state.reserve);
    assert_eq!(admit(), Ok(()));

    // A second claim names that very port, and the holder lets go before it reserves.
    let colliding = PortPublication::new(
        publication.bind(),
        HostPort::from_u16(port),
        8080,
        publication.protocol(),
    )
    .expect("publication");
    let mut second = record(9, 44);
    second.bundle = BundleId::new([6; 16]).expect("id");
    second.intent = NetworkIntent::new(
        published.intent.egress(),
        vec![std::net::Ipv4Addr::new(1, 1, 1, 1)],
        vec![colliding],
        second.profile,
    )
    .expect("intent");
    drop(elsewhere);
    let reserve = || {
        (state.broker)
            .reserve_recorded(slot_of(&second), &second.intent)
            .map(|held| held.len())
    };
    assert_eq!(reserve(), Err(Error::PortUnavailable));
    assert_eq!(ledger.ports(second.bundle, second.generation), Ok(None));

    // The next publishing claim, or the next prune pass, binds the endpoint for its owner.
    assert_eq!(admit(), Ok(()));
    assert_eq!(
        take(&publication, port).map(|_| ()),
        Err(Error::PortUnavailable),
        "the endpoint of the live translation has an owner again"
    );

    // Once the first bundle is released its translation is gone, and the port is anybody's.
    ledger.record_release(slot.0, slot.1).expect("released");
    state.recovered().settle(ledger, &state.reserve);
    assert_eq!(reserve(), Ok(1));
}

/// A second assignment that publishes `port` on `address`, with the bundle `id`.
fn naming(first: &AssignmentRecord, id: u8, address: [u8; 4], port: u16) -> AssignmentRecord {
    let publication = PortPublication::new(
        soma::HostBind::ipv4(address.into()).expect("bind"),
        HostPort::from_u16(port),
        8080,
        first.intent.publications()[0].protocol(),
    )
    .expect("publication");
    let mut naming = record(id, 44);
    naming.bundle = BundleId::new([id; 16]).expect("id");
    naming.intent = NetworkIntent::new(
        first.intent.egress(),
        vec![std::net::Ipv4Addr::new(1, 1, 1, 1)],
        vec![publication],
        naming.profile,
    )
    .expect("intent");
    naming.intent_digest = naming.intent.digest();
    naming
}

/// The same holder that lets go, for an assignment a broker built before ports were recorded
/// left behind: it has no port record, and its publication named its port. A port on another
/// address is no part of that endpoint and is still given.
#[test]
fn a_port_named_before_ports_were_recorded_is_never_given_to_another_claim() {
    let root = tempfile::tempdir().expect("state");
    let (automatic, publication) = publishing();
    let port = take(&publication, 0).expect("a free port").host_port();
    let published = naming(&automatic, 4, [127, 0, 0, 1], port);
    Ledger::open(&root.path().join("ledger"))
        .expect("the previous process")
        .record_assignment(&published)
        .expect("assigned");
    let state = state(root.path());
    let ledger = state.broker.ledger();
    assert_eq!(
        ledger.ports(published.bundle, published.generation),
        Ok(None)
    );

    let elsewhere = take(&publication, port).expect("held elsewhere");
    *state.recovered() = startup::rebind(&state.broker);
    let admit = || state.recovered().admit_publishing(ledger, &state.reserve);
    assert_eq!(admit(), Ok(()));
    drop(elsewhere);

    let reserve = |claim: &AssignmentRecord| {
        (state.broker)
            .reserve_recorded(slot_of(claim), &claim.intent)
            .map(|held| held.len())
    };
    let colliding = naming(&published, 6, [127, 0, 0, 1], port);
    assert_eq!(reserve(&colliding), Err(Error::PortUnavailable));
    assert_eq!(
        reserve(&naming(&published, 7, [0, 0, 0, 0], port)),
        Err(Error::PortUnavailable),
        "the wildcard would take the endpoint of the live translation too"
    );
    assert_eq!(reserve(&naming(&published, 8, [127, 0, 0, 2], port)), Ok(1));

    // The endpoint is bound for its owner at the port its publication named.
    assert_eq!(admit(), Ok(()));
    assert_eq!(
        take(&publication, port).map(|_| ()),
        Err(Error::PortUnavailable)
    );
}
