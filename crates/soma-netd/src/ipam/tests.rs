use std::collections::BTreeSet;

use super::*;

fn plan(third: u8) -> SubnetPlan {
    SubnetPlan::new(Ipv4Addr::new(10, third, 0, 0), 16).expect("plan")
}

#[test]
fn leases_are_consecutive_slash_30s_with_gateway_then_guest() {
    let lease = plan(200).lease(3).expect("in range");
    assert_eq!(lease.cidr().to_string(), "10.200.0.12/30");
    assert_eq!(lease.host(), Ipv4Addr::new(10, 200, 0, 13));
    assert_eq!(lease.guest(), Ipv4Addr::new(10, 200, 0, 14));
    assert_eq!(lease.prefix_length(), 30);
    assert_eq!(plan(200).capacity(), 16_384);
    assert!(plan(200).lease(16_384).is_none());
    assert_eq!(
        SubnetPlan::new(Ipv4Addr::new(10, 0, 0, 0), 30).expect_err("too small"),
        Error::InvalidProfile("plan prefix length")
    );
}

#[test]
fn allocator_is_bounded_and_never_reuses_inside_a_generation() {
    let generation = CleanupGeneration::new(1).expect("nonzero");
    let mut ipam = Ipam::new(plan(200), plan(201), generation, 2).expect("ipam");
    let first = ipam.allocate().expect("first");
    let second = ipam.allocate().expect("second");
    assert_eq!(first.guest.index(), 0);
    assert_eq!(second.guest.index(), 1);
    assert_eq!(second.transit.host(), Ipv4Addr::new(10, 201, 0, 5));
    assert_eq!(
        ipam.allocate().expect_err("exhausted"),
        Error::PoolExhausted
    );
    assert_eq!(ipam.next_generation().expect("bump").get(), 2);
    assert_eq!(
        ipam.allocate()
            .expect("reuse in new generation")
            .guest
            .index(),
        0
    );
    assert_eq!(
        Ipam::new(plan(200), plan(201), generation, 0).expect_err("zero"),
        Error::InvalidProfile("lease limit")
    );
}

#[test]
fn a_recycled_index_is_reused_and_a_live_one_is_not_handed_out_twice() {
    let generation = CleanupGeneration::new(1).expect("nonzero");
    let mut ipam = Ipam::new(plan(200), plan(201), generation, 2).expect("ipam");
    let first = ipam.allocate().expect("first");
    let second = ipam.allocate().expect("second");
    assert_eq!(ipam.allocate().expect_err("full"), Error::PoolExhausted);
    ipam.recycle(first.guest.index());
    // Recycling twice or recycling an index never handed out must not mint a duplicate.
    ipam.recycle(first.guest.index());
    ipam.recycle(99);
    let third = ipam.allocate().expect("recycled");
    assert_eq!(third.guest.index(), first.guest.index());
    assert_eq!(
        ipam.allocate().expect_err("full again"),
        Error::PoolExhausted
    );
    assert_ne!(third.guest.index(), second.guest.index());
}

/// An index whose addresses a bundle not yet reaped still holds refuses every bundle built
/// on it, so it must not be the next one tried while another is left.
#[test]
fn an_index_no_bundle_could_be_built_on_is_tried_after_every_other() {
    let generation = CleanupGeneration::new(1).expect("nonzero");
    let mut ipam = Ipam::new(plan(200), plan(201), generation, 3).expect("ipam");
    let mut take = |set_aside: bool| {
        let index = ipam.allocate().expect("allocated").guest.index();
        if set_aside {
            ipam.set_aside(index);
            ipam.set_aside(index);
        }
        index
    };
    assert_eq!([take(true), take(true), take(false)], [0, 1, 2]);
    assert_eq!([take(false), take(false)], [0, 1], "nothing is lost");
    assert_eq!(ipam.allocate(), Err(Error::PoolExhausted));
}

#[test]
fn macs_are_locally_administered_unicast_and_unique_per_bundle() {
    let mut seen = BTreeSet::new();
    for index in 1..=512_u32 {
        let mut bytes = [0; 16];
        bytes[..4].copy_from_slice(&index.to_be_bytes());
        let macs = derive_macs(BundleId::new(bytes).expect("nonzero"));
        assert_eq!(macs.guest[0] & 0b11, 0b10);
        assert_eq!(macs.tap[0] & 0b11, 0b10);
        assert_ne!(macs.guest, macs.tap);
        assert!(seen.insert(macs.guest), "guest MAC collision at {index}");
        assert!(seen.insert(macs.tap), "tap MAC collision at {index}");
    }
    let bundle = BundleId::new([7; 16]).expect("nonzero");
    assert_eq!(derive_macs(bundle), derive_macs(bundle));
}
