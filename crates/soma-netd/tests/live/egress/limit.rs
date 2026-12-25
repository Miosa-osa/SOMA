//! The live proof that one guest cannot fill the connection table it shares with the host, and
//! that a bundle with every connection it may have is still given back whole.

use soma_netd::{EgressClass, TRACKED_CONNECTIONS, release};

use super::{bring_up, sandbox_flows, zone_flows};
use crate::live::{self, world};

#[test]
#[ignore = "requires CAP_NET_ADMIN inside the pinned privileged container"]
fn a_guest_holds_no_more_connections_than_its_limit_and_its_release_clears_them() {
    live::require_privilege();
    let _world = world::World::build();
    let state = tempfile::tempdir().expect("state dir");
    let broker = live::broker(state.path(), 16);
    let (mut assigned, mut guest) = bring_up(&broker, 0xe5, true);
    broker
        .set_egress(&mut assigned, EgressClass::PublicInternet, false)
        .expect("open");

    let limit = usize::try_from(TRACKED_CONNECTIONS).expect("limit");
    for flow in 0..limit + 2_000 {
        let source = u16::try_from(1_024 + flow).expect("source port");
        guest.udp_send(world::PUBLIC_ADDRESS, source, 9);
    }
    let held = sandbox_flows(&assigned);
    assert!(
        (limit - 100..=limit).contains(&held),
        "the guest holds {held} connections"
    );
    let zone = zone_flows(&assigned);
    assert!(
        (limit - 100..=limit).contains(&zone),
        "and the host holds {zone} for it"
    );

    drop(guest);
    let bundle_zone = assigned.bundle().zone().get();
    let released = release(&broker, assigned);
    assert!(released.complete, "{released:?}");
    assert_eq!(super::tracked(Some(bundle_zone)), 0);
}
