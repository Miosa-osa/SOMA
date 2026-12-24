use std::net::Ipv4Addr;

use super::*;
use crate::{CleanupGeneration, SubnetPlan};

fn allocator() -> Allocator {
    let plan = |third| SubnetPlan::new(Ipv4Addr::new(10, third, 0, 0), 16).expect("plan");
    let generation = CleanupGeneration::new(2).expect("generation");
    Allocator::new(Ipam::new(plan(200), plan(201), generation, 64).expect("ipam"))
}

#[test]
fn a_restarted_broker_never_hands_out_what_an_assigned_bundle_still_holds() {
    let mut allocator = allocator();
    let held_leases = BTreeSet::from([0, 3, 7]);
    let held_zones = BTreeSet::from([1, 4]);
    allocator.reserve(&held_leases, &held_zones);
    let mut leases = BTreeSet::new();
    let mut zones = BTreeSet::new();
    for _ in 0..20 {
        let (pair, zone) = allocator.take(&BTreeSet::new()).expect("take");
        assert!(
            leases.insert(pair.guest.index()),
            "an index is handed out once"
        );
        zones.insert(zone.get());
    }
    assert!(leases.is_disjoint(&held_leases), "{leases:?}");
    assert!(zones.is_disjoint(&held_zones), "{zones:?}");
    assert!(
        leases.contains(&1) && leases.contains(&2),
        "free indices are still used"
    );
}

/// A start that cannot read the ledger knows no live lease, so it hands out none.
#[test]
fn no_bundle_is_given_addresses_until_the_assigned_ones_are_reserved() {
    let root = tempfile::tempdir().expect("state");
    let broker = crate::Broker::for_test(root.path());
    let unreadable = root.path().join("ledger").join("00-00000001.assigned");
    std::fs::write(&unreadable, b"not a record").expect("write");
    assert!(
        broker.reserve_assigned().is_err(),
        "the start cannot read it"
    );
    assert!(broker.take_leases().is_err(), "nothing is handed out");

    // The ledger can be read again, and names a bundle holding index 7 and zone 8.
    std::fs::remove_file(&unreadable).expect("remove");
    let live = crate::ledger::test_record(4, 33);
    broker.ledger().record_assignment(&live).expect("assigned");
    for _ in 0..12 {
        let (pair, zone) = broker.take_leases().expect("take");
        assert_ne!(pair.guest.index(), live.lease_index);
        assert_ne!(zone, live.zone);
    }
}

/// The pool of a previous process holds the first addresses and is in no record. One route of a
/// bundle, of its lease or of its transit, is enough for its index to be passed over.
#[test]
fn addresses_a_previous_process_left_routed_are_given_out_only_once_they_are_free() {
    let mut allocator = allocator();
    let cidr = |third, last| Cidr::V4(Ipv4Addr::new(10, third, 0, last), 30);
    let routed = BTreeSet::from([cidr(200, 0), cidr(201, 4), cidr(200, 8), cidr(201, 8)]);
    let mut given = Vec::new();
    while let Ok((pair, _)) = allocator.take(&routed) {
        given.push(pair.guest.index());
    }
    assert_eq!(given, (3..64).collect::<Vec<_>>());

    let (pair, _) = allocator.take(&BTreeSet::new()).expect("reaped");
    assert!(pair.guest.index() < 3);
}

/// A damaged record can name the last zone, which is never handed out. The counter wrapped past it
/// and the start never ended.
#[test]
fn a_record_that_names_the_last_zone_does_not_hold_up_the_start() {
    let mut allocator = allocator();
    allocator.reserve(&BTreeSet::new(), &BTreeSet::from([2, u16::MAX]));
    let (_, zone) = allocator.take(&BTreeSet::new()).expect("a free zone");
    assert!(![2, u16::MAX].contains(&zone.get()));
}

#[test]
fn nothing_held_reserves_nothing() {
    let mut allocator = allocator();
    allocator.reserve(&BTreeSet::new(), &BTreeSet::new());
    let (pair, zone) = allocator.take(&BTreeSet::new()).expect("take");
    assert_eq!((pair.guest.index(), zone.get()), (0, 1));
}
