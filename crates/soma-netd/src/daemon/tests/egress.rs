//! A deny has the last word over an open its client stopped waiting for.
//!
//! The bundle is one whose egress is already open, so an open that is applied is answered
//! without touching a ruleset, and one that is refused is told apart by its reply.

use std::os::fd::OwnedFd;

use super::{BRIEFLY, Owned, State, assigned, record, slot_of, state};
use crate::{
    EgressClass, Error, NetworkIntent, PeerIdentity, Reply, Request, daemon::egress::set_egress,
    error_code, seqpacket_pair,
};

const OWNER: u32 = 7;

/// An activated assignment with open egress, and the request that opens it.
fn opened() -> (Owned, Request) {
    let mut open = record(4, 33);
    open.intent = NetworkIntent::new(
        EgressClass::PublicInternet,
        Vec::new(),
        Vec::new(),
        open.profile,
    )
    .expect("intent");
    let request = Request::SetEgress {
        instance: open.instance,
        bundle: open.bundle,
        generation: open.generation,
        egress: EgressClass::PublicInternet,
        dns: false,
    };
    let mut assigned = assigned(open);
    assigned.active = true;
    let owned = Owned {
        peer: OWNER,
        assigned,
    };
    (owned, request)
}

fn asked(state: &State, connection: &OwnedFd, request: &Request) -> Reply {
    set_egress(state, connection, PeerIdentity::new(OWNER, 0, 1), request)
}

#[test]
fn an_open_whose_client_is_gone_is_not_applied() {
    let root = tempfile::tempdir().expect("state");
    let state = state(root.path());
    let (owned, open) = opened();
    state.own(owned);
    let (connection, client) = seqpacket_pair().expect("pair");
    assert!(matches!(
        asked(&state, &connection, &open),
        Reply::EgressSet { open: true, .. }
    ));

    drop(client);

    assert!(matches!(
        asked(&state, &connection, &open),
        Reply::Failed(_)
    ));
    assert!(state.maps().busy.is_empty(), "the slot is given back");
}

/// A deny told that the bundle is not assigned is one its client stops asking for.
#[test]
fn a_change_waits_for_the_one_being_applied_and_is_never_told_not_assigned() {
    let root = tempfile::tempdir().expect("state");
    let state = state(root.path());
    let (owned, change) = opened();
    let slot = slot_of(owned.assigned.record());
    state.own(owned);
    let (connection, _client) = seqpacket_pair().expect("pair");

    let working = state.disown(slot).expect("another change takes the bundle");
    let answer = std::thread::scope(|scope| {
        let waiting = scope.spawn(|| asked(&state, &connection, &change));
        std::thread::sleep(BRIEFLY);
        state.own(working);
        waiting.join().expect("joined")
    });
    assert!(matches!(answer, Reply::EgressSet { .. }), "{answer:?}");

    // Only a bundle nobody holds and nobody is working on is not assigned.
    drop(state.hold(slot, OWNER, BRIEFLY).expect("free"));
    state.settle(slot);
    assert_eq!(
        asked(&state, &connection, &change),
        Reply::Failed(error_code(&Error::NotAssigned))
    );
    assert!(state.maps().busy.is_empty());
}
