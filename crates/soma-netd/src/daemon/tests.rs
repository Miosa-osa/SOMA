//! Slot custody and recovered host endpoints, driven through the daemon's own request paths.
//!
//! Nothing here creates a kernel object: the broker is opened over a temporary state directory
//! without the privilege probe, the assignments are records and stand-in descriptors, and the
//! endpoints are real sockets on loopback.

use std::{
    fs::File,
    net::Ipv4Addr,
    path::Path,
    time::{Duration, Instant},
};

use soma::{HostBind, HostPort, PortPublication, TransportProtocol};
use soma_guest::LaunchNetwork;

use super::{Owned, Slot, State, claim::claim, endpoints::Endpoints, startup, teardown};
use crate::{
    Assigned, AssignmentRecord, Broker, BundleNames, EgressClass, Error, Ipam, NetworkIntent,
    PeerIdentity, PortReservation, Reply, Step, SterileBundle, derive_macs, error_code, ingress,
    ledger::test_record as record, namespace::NetNamespace, profile::tests::test_profile,
    recover::rebind_publications, seqpacket_pair,
};

fn state(root: &Path) -> State {
    State::new(Broker::for_test(root), 0)
}

fn slot_of(record: &AssignmentRecord) -> Slot {
    (record.bundle, record.generation)
}

/// An assignment as the daemon holds it, standing on descriptors of `/dev/null`.
fn assigned(record: AssignmentRecord) -> Assigned {
    let profile = test_profile();
    let leases = Ipam::new(
        profile.leases().clone(),
        profile.transit().clone(),
        record.generation,
        4,
    )
    .and_then(|mut ipam| ipam.allocate())
    .expect("lease");
    let launch = LaunchNetwork::new(
        record.vsock_cid,
        record.generation.get(),
        record.guest_mac,
        leases.guest.guest().octets(),
        leases.guest.prefix_length(),
        leases.guest.host().octets(),
        [1, 1, 1, 1],
        record.time_sample_nanos,
    )
    .expect("launch");
    Assigned {
        bundle: SterileBundle {
            id: record.bundle,
            generation: record.generation,
            names: BundleNames::new(&record.bundle.short_hex()),
            namespace: NetNamespace::open(Path::new("/dev/null")).expect("stand-in"),
            tap: File::open("/dev/null").expect("stand-in").into(),
            leases,
            macs: derive_macs(record.bundle),
            zone: record.zone,
            ruleset: [0; 32],
        },
        launch,
        reservations: Vec::new(),
        published: Vec::new(),
        activation: None,
        activated: None,
        active: false,
        current: record.intent.clone(),
        record,
    }
}

/// A record whose intent publishes one loopback TCP port chosen by the kernel.
fn publishing() -> (AssignmentRecord, PortPublication) {
    let publication = PortPublication::new(
        HostBind::loopback_v4(),
        HostPort::Automatic,
        80,
        TransportProtocol::Tcp,
    )
    .expect("publication");
    let mut published = record(4, 33);
    published.intent = NetworkIntent::new(
        EgressClass::PublicInternet,
        vec![Ipv4Addr::new(1, 1, 1, 1)],
        vec![publication.clone()],
        published.profile,
    )
    .expect("intent");
    published.intent_digest = published.intent.digest();
    (published, publication)
}

/// Records `published` as a previous process left it: assigned, its resolved port recorded, and
/// the socket that reserved the port gone. Answers that port.
fn left_by_a_previous_process(state: &State, published: &AssignmentRecord) -> u16 {
    let ledger = state.broker.ledger();
    ledger.record_assignment(published).expect("assigned");
    let port = ingress::reserve(published.intent.publications()).expect("reserved")[0].host_port();
    ledger
        .record_ports(published.bundle, published.generation, &[port])
        .expect("ports");
    port
}

fn take(publication: &PortPublication, port: u16) -> Result<PortReservation, Error> {
    ingress::reserve_at(publication, port)
}

fn no_socket(_: &PortPublication, _: u16) -> Result<PortReservation, Error> {
    Err(Error::Kernel {
        step: Step::Socket,
        errno: libc::EMFILE,
    })
}

const BRIEFLY: Duration = Duration::from_millis(50);

#[test]
fn one_request_at_a_time_holds_a_slot_and_a_refused_peer_holds_nothing() {
    let root = tempfile::tempdir().expect("state");
    let state = state(root.path());
    let held = record(4, 33);
    let slot = slot_of(&held);
    state.own(Owned {
        peer: 7,
        assigned: assigned(held),
    });

    assert_eq!(
        state.hold(slot, 8, BRIEFLY).map(|_| ()),
        Err(Error::Unauthorized("assignment owner"))
    );
    let owner = state
        .hold(slot, 7, Duration::ZERO)
        .expect("a refused peer must leave the slot free for its owner")
        .expect("the owner is handed the live assignment");
    assert_eq!(
        state.hold(slot, 7, BRIEFLY).map(|_| ()),
        Err(Error::InvalidState("assignment in flight")),
        "a second release of a held slot must wait, not conclude that only the ledger names it"
    );
    state.own(owner);

    // An activation or an egress change takes the assignment out the same way.
    let working = state.disown(slot).expect("the assignment is back");
    assert_eq!(
        state.hold(slot, 7, BRIEFLY).map(|_| ()),
        Err(Error::InvalidState("assignment in flight"))
    );
    std::thread::scope(|scope| {
        let waiting = scope.spawn(|| state.hold(slot, 7, Duration::from_secs(30)));
        std::thread::sleep(BRIEFLY);
        let started = Instant::now();
        state.own(working);
        let handed = waiting.join().expect("joined").expect("held");
        assert!(handed.is_some(), "the waiter is handed what was given back");
        assert!(started.elapsed() < Duration::from_secs(10), "it was woken");
    });
    // The assignment is now out with the waiter's hold; ending that hold frees the slot.
    state.settle(slot);
    assert!(matches!(state.hold(slot, 7, Duration::ZERO), Ok(None)));
}

#[test]
fn a_start_binds_published_ports_again_and_every_complete_release_gives_them_up() {
    let root = tempfile::tempdir().expect("state");
    let state = state(root.path());
    let (published, publication) = publishing();
    let slot = slot_of(&published);
    let port = left_by_a_previous_process(&state, &published);

    *state.recovered() = startup::rebind(&state.broker);
    assert_eq!(
        take(&publication, port).map(|_| ()),
        Err(Error::PortUnavailable),
        "the endpoint of a live translation has an owner again"
    );

    // The release that tore the bundle down wrote its record but could not make it durable, so
    // it was answered incomplete. This is its replay.
    state
        .broker
        .ledger()
        .record_release(slot.0, slot.1)
        .expect("release record");
    let peer = PeerIdentity::new(published.owner, 0, 1);
    assert_eq!(
        teardown::release_request(&state, peer, slot),
        Reply::Released { complete: true }
    );
    take(&publication, port).expect("a released bundle's host port is free again");
}

#[test]
fn a_release_never_replayed_does_not_keep_its_host_port_for_the_life_of_the_broker() {
    // Once with the release record still there, and once after it was pruned as well.
    for pruned in [false, true] {
        let root = tempfile::tempdir().expect("state");
        let state = state(root.path());
        let ledger = state.broker.ledger();
        let (published, publication) = publishing();
        let slot = slot_of(&published);
        let port = left_by_a_previous_process(&state, &published);
        *state.recovered() = startup::rebind(&state.broker);

        // The bundle is still assigned: the pass that prunes must leave its endpoint alone.
        state.recovered().settle(ledger);
        assert_eq!(
            take(&publication, port).map(|_| ()),
            Err(Error::PortUnavailable)
        );

        // Its release wrote the record and was answered incomplete, and the peer never asked
        // again.
        ledger
            .record_release(slot.0, slot.1)
            .expect("release record");
        if pruned {
            assert_eq!(ledger.prune_released(Duration::ZERO, &|_| false), Ok(1));
        }
        state.recovered().settle(ledger);
        take(&publication, port).expect("the host port of a released bundle is free again");
    }
}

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

    // Another process holding the port is not starvation: nothing else can take it either.
    let elsewhere = take(&publication, port).expect("held elsewhere");
    let conflicted = rebind_publications(ledger, &take).expect("ledger");
    assert_eq!(conflicted.failed, [published.bundle.short_hex()]);
    assert!(conflicted.starved.is_empty());
    drop(elsewhere);

    // No socket to bind it with: the port is free and the translation is live.
    let rebound = rebind_publications(ledger, &no_socket).expect("ledger");
    assert!(rebound.held.is_empty());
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

    // A starved endpoint another process took in the meantime is judged as the start would
    // have judged it: nothing else can reserve it, so publishing is not refused for it.
    let mut taken = Endpoints::from(rebind_publications(ledger, &no_socket).expect("ledger"));
    assert_eq!(taken.admit_publishing(ledger, &take), Ok(()));
    assert_eq!(taken.admit_publishing(ledger, &no_socket), Ok(()));

    // A released bundle has no translation left to own.
    let mut gone = Endpoints::from(rebind_publications(ledger, &no_socket).expect("ledger"));
    ledger.record_release(slot.0, slot.1).expect("released");
    assert_eq!(gone.admit_publishing(ledger, &no_socket), Ok(()));
}
