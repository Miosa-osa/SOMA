//! A claim asked again of a broker that did not make its first assignment, and a new one released
//! while it is handed over.

use std::os::{fd::AsFd as _, unix::net::UnixStream};

use super::{BRIEFLY, assigned, record, slot_of, state};
use crate::{
    AssignmentRecord, BundleId, Error, NetworkIntent, PeerIdentity, Reply,
    daemon::{
        State,
        claim::{claim, hand_over},
    },
    error_code,
    namespace::NetNamespace,
    receive_tap, seqpacket_pair,
};

/// Claims as `record` was claimed, but by `peer` and with `vsock_cid`.
fn ask(state: &State, record: &AssignmentRecord, peer: u32, vsock_cid: u32) -> Reply {
    let (connection, _peer_end) = seqpacket_pair().expect("pair");
    let intent: &NetworkIntent = &record.intent;
    let request = (record.instance, record.operation, vsock_cid, intent);
    claim(state, &connection, PeerIdentity::new(peer, 0, 1), request)
}

/// Only the ledger names what a previous process assigned. The peer is asked what a replay is
/// asked, and a bundle that cannot be given back is never joined by a second one.
#[test]
fn a_claim_a_previous_process_assigned_is_not_given_a_second_bundle_beside_the_first() {
    let root = tempfile::tempdir().expect("state");
    let state = state(root.path());
    let ledger = state.broker.ledger();
    let earlier = record(4, 33);
    ledger.record_assignment(&earlier).expect("assigned");

    assert_eq!(
        ask(&state, &earlier, earlier.owner + 1, 33),
        Reply::Failed(error_code(&Error::Unauthorized("assignment owner")))
    );
    assert_eq!(
        ask(&state, &earlier, earlier.owner, 34),
        Reply::Failed(error_code(&Error::ReplayMismatch))
    );
    // Whether the bundle was activated cannot be read, because its namespace pin is not there.
    assert!(matches!(
        ask(&state, &earlier, earlier.owner, 33),
        Reply::Failed(_)
    ));
    let unreleased = ledger.unreleased().expect("ledger");
    assert_eq!(unreleased, [earlier]);
    let maps = state.maps();
    assert!(maps.pending.is_empty() && maps.busy.is_empty());
}

/// The bundle of a claim that could not be delivered and whose release did not end stays the
/// claim's: asked again, the claim finishes that release or is refused, and takes no second one.
#[test]
fn a_claim_whose_bundle_was_neither_delivered_nor_released_is_not_given_a_second_one() {
    let root = tempfile::tempdir().expect("state");
    let state = state(root.path());
    // As a start does, so what follows is an assignment of this process.
    state.broker.reserve_assigned().expect("ledger");
    let ledger = state.broker.ledger();
    let first = record(4, 33);
    ledger.record_assignment(&first).expect("assigned");
    // A pin that is no namespace fails the release whatever privilege the test has.
    let pins = root.path().join("ns");
    std::fs::create_dir_all(&pins).expect("pins");
    let pin = pins.join(first.bundle.short_hex());
    std::fs::write(&pin, b"").expect("pin");
    let mut undeliverable = assigned(first.clone());
    undeliverable.bundle.namespace = NetNamespace::open(&pin).expect("stand-in");

    let (connection, _peer_end) = seqpacket_pair().expect("pair");
    let peer = PeerIdentity::new(first.owner, 0, 1);
    let refused = hand_over(&state, &connection, peer, undeliverable);
    assert!(matches!(refused, Reply::Failed(_)));
    assert_eq!(ledger.unreleased(), Ok(vec![first.clone()]));

    std::fs::write(&pin, b"").expect("pin");
    assert_eq!(
        ask(&state, &first, first.owner, 33),
        Reply::Failed(error_code(&Error::InvalidState("not gone")))
    );
    assert_eq!(ledger.unreleased(), Ok(vec![first]));
    let maps = state.maps();
    assert!(maps.pending.is_empty() && maps.busy.is_empty());
}

/// The packet with the descriptor names the bundle, so its peer may ask for the release before the
/// claim is recorded. That release must find the bundle taken, not one only the ledger names.
#[test]
fn a_peer_learns_the_name_of_its_bundle_only_once_a_release_of_it_waits() {
    let root = tempfile::tempdir().expect("state");
    let state = state(root.path());
    let claimed = record(4, 33);
    let (slot, owner) = (slot_of(&claimed), claimed.owner);
    let mut bundle = assigned(claimed);
    bundle.activation = Some(soma_guest::ActivationChallenge::from_bytes([4; 32]).expect("fresh"));
    let (connection, client) = seqpacket_pair().expect("pair");
    let client = UnixStream::from(client);
    client.set_read_timeout(Some(BRIEFLY)).expect("limit");

    let peer = PeerIdentity::new(owner, 0, 1);
    let maps = state.maps();
    std::thread::scope(|scope| {
        let handing = scope.spawn(|| hand_over(&state, &connection, peer, bundle));
        let early = receive_tap(client.as_fd()).is_ok();
        drop(maps);
        assert!(!early, "the bundle was named while its slot was free");
        assert!(matches!(
            handing.join().expect("joined"),
            Reply::Claimed { .. }
        ));
    });
    receive_tap(client.as_fd()).expect("the descriptor");
    let held = state.hold(slot, owner, BRIEFLY).expect("held");
    assert!(held.is_some(), "the release is handed the live assignment");
}

/// The host admits a claim against its own copy of the profile, so a copy that differs is refused
/// before anything is taken, and a record an earlier broker wrote for such a claim stands in the
/// way of nothing after a restart.
#[test]
fn a_claim_under_another_profile_is_refused_and_an_older_record_of_one_stays_readable() {
    let root = tempfile::tempdir().expect("state");
    let first = state(root.path());
    let foreign = record(4, 33);
    assert_ne!(foreign.intent.profile(), first.broker.profile().digest());
    first.pool().push_back(assigned(record(5, 34)).bundle);

    let refused = Reply::Failed(error_code(&Error::InvalidProfile("another")));
    assert_eq!(ask(&first, &foreign, foreign.owner, 33), refused);
    assert_eq!(first.pool().len(), 1, "no bundle is spent on it");
    assert!(first.maps().pending.is_empty());
    let ledger = first.broker.ledger();
    assert_eq!(ledger.unreleased(), Ok(Vec::new()));

    let mut older = foreign;
    older.profile = first.broker.profile().digest();
    ledger.record_assignment(&older).expect("assigned");
    let restarted = state(root.path());
    assert_eq!(restarted.broker.reserve_assigned(), Ok(1));
    let ledger = restarted.broker.ledger();
    assert_eq!(ledger.unreleased(), Ok(vec![older.clone()]));
    ledger
        .record_release(older.bundle, older.generation)
        .expect("released");
    assert!(
        ledger
            .lookup(older.bundle, older.generation)
            .expect("entry")
            .released
    );
}

/// A machine host keeps the profile it was started with, and claims under it when its guest
/// restarts itself. Refusing that claim ended a sandbox, and deleted its workspace, because of a
/// change an operator made while it ran.
#[test]
fn a_sandbox_served_before_the_profile_changed_is_not_refused_when_its_guest_restarts() {
    let root = tempfile::tempdir().expect("state");
    let state = state(root.path());
    let ledger = state.broker.ledger();
    let mut served = record(4, 33);
    served.bundle = BundleId::new([9; 16]).expect("id");
    assert_ne!(served.intent.profile(), state.broker.profile().digest());
    ledger.record_assignment(&served).expect("assigned");
    ledger
        .record_release(served.bundle, served.generation)
        .expect("released");
    // The start reserved what is assigned. A record damaged since takes nothing from this one.
    assert_eq!(state.broker.reserve_assigned(), Ok(0));
    std::fs::write(root.path().join("ledger/00-00000001.assigned"), b"junk").expect("damaged");

    let mismatch = Reply::Failed(error_code(&Error::InvalidProfile("another")));
    let mut again = record(5, 33);
    // Its release removes the pin it stands on, so that is a file of this test and no device.
    let pin = root.path().join("pin");
    std::fs::write(&pin, b"").expect("pin");
    let mut bundle = assigned(record(6, 34)).bundle;
    bundle.namespace = NetNamespace::open(&pin).expect("stand-in");
    state.pool().push_back(bundle);
    assert_eq!(ask(&state, &again, served.owner + 1, 33), mismatch);
    let (instance, owner) = (again.instance, served.owner);
    again.instance = crate::InstanceId::new([7; 16]).expect("id");
    assert_eq!(ask(&state, &again, owner, 33), mismatch, "another sandbox");
    again.instance = instance;
    let resolvers = vec![std::net::Ipv4Addr::new(9, 9, 9, 9)];
    let class = served.intent.egress();
    again.intent = served.intent.with_egress(class, resolvers).expect("intent");
    assert_eq!(ask(&state, &again, owner, 33), mismatch, "another intent");
    assert_eq!(state.pool().len(), 1, "no bundle is spent on any of them");

    // The claim itself passes, and fails only on the stand-in it is then given.
    again = record(5, 33);
    let reply = ask(&state, &again, served.owner, 33);
    assert!(matches!(reply, Reply::Failed(_)) && reply != mismatch);
    assert!(state.pool().is_empty(), "it took a bundle");
}
