//! A deny has the last word over an open its client stopped waiting for.
//!
//! The bundle is one whose egress is already open, so an open that is applied is answered
//! without touching a ruleset, and one that is refused is told apart by its reply.

use std::os::fd::OwnedFd;

use super::{BRIEFLY, Owned, State, assigned, record, slot_of, state};
use crate::{
    EgressClass, Error, InstanceId, NetworkIntent, PeerIdentity, Reply, Request, Step,
    daemon::{connect::connect, custody::Earlier, egress::set_egress},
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

/// After a restart only the ledger names a live bundle, and it answers for the owner as the lost
/// assignment did. The namespace here is a stand-in nothing can enter, so a request that passes
/// every check fails at the kernel; the live suite carries one through. The record is of another
/// profile than the broker serves, as after an operator changed it.
#[test]
fn a_bundle_a_previous_process_assigned_is_its_owners_to_dial_and_change() {
    let root = tempfile::tempdir().expect("state");
    let state = state(root.path());
    let earlier = record(4, 33);
    assert_ne!(earlier.profile, state.broker.profile().digest());
    let slot = slot_of(&earlier);
    let ledger = state.broker.ledger();
    ledger.record_assignment(&earlier).expect("assigned");
    let pins = state.broker.namespace_dir();
    std::fs::create_dir_all(pins).expect("pins");
    std::fs::write(pins.join(earlier.bundle.short_hex()), b"").expect("pin");
    let (connection, _client) = seqpacket_pair().expect("pair");
    let ask = |uid, instance| {
        let change = Request::SetEgress {
            instance,
            bundle: slot.0,
            generation: slot.1,
            egress: EgressClass::PublicInternet,
            dns: false,
        };
        let peer = PeerIdentity::new(uid, 0, 1);
        [
            set_egress(&state, &connection, peer, &change),
            connect(&state, &connection, peer, (instance, slot.0, slot.1, 9223)),
        ]
    };
    let refused = |error: &Error| [0; 2].map(|_| Reply::Failed(error_code(error)));
    let stranger = InstanceId::new([9; 16]).expect("id");
    let unauthorized = refused(&Error::Unauthorized("assignment owner"));

    assert_eq!(ask(earlier.owner + 1, earlier.instance), unauthorized);
    assert_eq!(ask(earlier.owner, stranger), unauthorized);
    let entering = Error::Kernel {
        step: Step::EnterNamespace,
        errno: libc::EINVAL,
    };
    assert_eq!(ask(earlier.owner, earlier.instance), refused(&entering));
    assert!(state.maps().busy.is_empty(), "the slot is given back");

    ledger.record_release(slot.0, slot.1).expect("released");
    assert_eq!(
        ask(earlier.owner, earlier.instance),
        refused(&Error::NotAssigned),
        "a released bundle is nobody's"
    );
}

/// A window this process opened on an earlier process's bundle is not one the start left open.
#[test]
fn a_bundle_this_process_changed_is_not_put_back_to_its_base() {
    let root = tempfile::tempdir().expect("state");
    let state = state(root.path());
    let earlier = record(4, 33);
    let slot = slot_of(&earlier);
    assert_eq!(state.hold_earlier(&earlier), Earlier::Held);
    state.settle(slot);
    (state.maps().earlier).insert(slot, earlier.intent.clone());
    assert_eq!(state.hold_earlier(&earlier), Earlier::Ours);
}
