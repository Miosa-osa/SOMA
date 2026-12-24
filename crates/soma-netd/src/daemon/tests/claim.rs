//! A claim asked again of a broker that did not make its first assignment.

use super::{assigned, record, state};
use crate::{
    AssignmentRecord, Error, NetworkIntent, PeerIdentity, Reply,
    daemon::{
        State,
        claim::{claim, hand_over},
    },
    error_code,
    namespace::NetNamespace,
    seqpacket_pair,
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
