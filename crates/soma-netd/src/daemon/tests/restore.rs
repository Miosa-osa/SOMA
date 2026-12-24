//! The retry of a bundle a start could not put back to its base, beside a release of it.

use std::cell::Cell;

use super::{BRIEFLY, record, slot_of, startup, state};
use crate::{
    AssignmentRecord, Broker, BundleId, EgressClass, Error, NetworkIntent,
    daemon::State,
    recover::{
        Closed, RestoreReport,
        unrestored::{Attempt, Unrestored},
    },
};

/// An unreleased record a previous process claimed with no egress, whose namespace pin exists
/// and which the start could not close.
fn left_open(state: &State, id: u8) -> (AssignmentRecord, Unrestored) {
    let mut denied = record(id, 33);
    denied.bundle = BundleId::new([id; 16]).expect("id");
    denied.intent = NetworkIntent::new(EgressClass::Denied, Vec::new(), Vec::new(), denied.profile)
        .expect("intent");
    denied.intent_digest = denied.intent.digest();
    let ledger = state.broker.ledger();
    ledger.record_assignment(&denied).expect("assigned");
    let pins = state.broker.namespace_dir();
    std::fs::create_dir_all(pins).expect("pins");
    std::fs::write(pins.join(denied.bundle.short_hex()), b"").expect("pin");
    let report = RestoreReport {
        failed: vec![denied.bundle.short_hex()],
        ..RestoreReport::default()
    };
    (denied, Unrestored::of(&report))
}

/// The retry renders a ruleset and flushes the bundle's conntrack zone. A release of the same
/// bundle tears it down and hands that zone to the next bundle, so the two must never run at
/// once, and a bundle released since the retry listed it must not be touched at all.
#[test]
fn the_retry_works_on_a_bundle_only_while_it_holds_its_slot() {
    let root = tempfile::tempdir().expect("state");
    let state = state(root.path());
    let (denied, mut unrestored) = left_open(&state, 4);
    let slot = slot_of(&denied);
    let closes = Cell::new(0);
    let close = |_: &Broker, record: &AssignmentRecord| {
        closes.set(closes.get() + 1);
        assert_eq!(
            state
                .hold(slot_of(record), record.owner, BRIEFLY)
                .map(|_| ()),
            Err(Error::InvalidState("assignment in flight")),
            "a release that arrives during the retry waits for it"
        );
        Closed::Failed
    };

    // A release is tearing the bundle down: the retry leaves it for a later pass.
    assert!(matches!(state.hold(slot, denied.owner, BRIEFLY), Ok(None)));
    startup::restore_again(&state, &mut unrestored, &close);
    assert_eq!(closes.get(), 0, "nothing was rendered under the release");
    assert!(!unrestored.is_empty(), "it is tried again");

    // That release ends without a release record: the bundle is still open, and the retry
    // takes the slot for as long as it works and gives it back.
    state.settle(slot);
    startup::restore_again(&state, &mut unrestored, &close);
    assert_eq!(closes.get(), 1);
    assert!(!unrestored.is_empty());
    assert!(matches!(state.hold(slot, denied.owner, BRIEFLY), Ok(None)));
    state.settle(slot);

    // The retry listed the bundle, and a release completed before it took the slot: the zone
    // may be another bundle's now.
    state
        .broker
        .ledger()
        .record_release(slot.0, slot.1)
        .expect("released");
    assert_eq!(
        startup::bases::close_held(&state, &denied, &close),
        Attempt::Dropped
    );
    assert_eq!(closes.get(), 1, "a released bundle is not touched");
    assert!(matches!(state.hold(slot, denied.owner, BRIEFLY), Ok(None)));
}

/// A bundle this process assigned has the ruleset this process gave it, and a claim still being
/// built under a record's identity has no slot to tell it from a previous process's record.
#[test]
fn the_retry_never_closes_a_bundle_this_process_assigned() {
    let root = tempfile::tempdir().expect("state");
    let state = state(root.path());
    let (denied, _) = left_open(&state, 4);
    let never = |_: &Broker, _: &AssignmentRecord| panic!("closed a bundle it must not touch");
    let identity = (denied.instance, denied.operation);

    state.maps().pending.insert(identity);
    assert_eq!(
        startup::bases::close_held(&state, &denied, &never),
        Attempt::Later
    );
    state.own(super::Owned {
        peer: denied.owner,
        assigned: super::assigned(denied.clone()),
    });
    assert_eq!(
        startup::bases::close_held(&state, &denied, &never),
        Attempt::Dropped
    );
    assert!(state.maps().busy.is_empty(), "no slot was taken for either");
}
