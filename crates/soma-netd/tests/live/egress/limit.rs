//! The live proof that one guest cannot fill the connection table it shares with the host, and
//! that a bundle which left thousands of tracked flows is still given back whole.

use std::time::Instant;

use soma_netd::{EgressClass, NEW_CONNECTION_BURST, NEW_CONNECTIONS_PER_SECOND, release};

use super::{bring_up, sandbox_flows, zone_flows};
use crate::live::{self, world};

/// More flows than the burst and what the rate adds while they are sent.
const ATTEMPTS: u16 = 20_000;
const FIRST_PORT: u16 = 1_024;

#[test]
#[ignore = "requires CAP_NET_ADMIN inside the pinned privileged container"]
fn a_guest_opens_connections_no_faster_than_its_rate_and_its_release_clears_them() {
    live::require_privilege();
    let _world = world::World::build();
    let state = tempfile::tempdir().expect("state dir");
    let broker = live::broker(state.path(), 16);
    let (mut assigned, mut guest) = bring_up(&broker, 0xe5, true);
    broker
        .set_egress(&mut assigned, EgressClass::PublicInternet, false)
        .expect("open");

    let started = Instant::now();
    for flow in 0..ATTEMPTS {
        guest.udp_send(world::PUBLIC_ADDRESS, FIRST_PORT + flow, 9);
    }
    // One more second for the packets still on their way through the kernel.
    let seconds = usize::try_from(started.elapsed().as_secs() + 2).expect("seconds");
    let burst = usize::try_from(NEW_CONNECTION_BURST).expect("burst");
    let rate = usize::try_from(NEW_CONNECTIONS_PER_SECOND).expect("rate");
    let allowed = burst..=burst + rate * seconds;
    let held = sandbox_flows(&assigned);
    assert!(allowed.contains(&held), "the guest holds {held} flows");
    let zone = zone_flows(&assigned);
    assert!(allowed.contains(&zone), "and the host holds {zone} for it");

    // A flow that was let in goes on however much it sends, though nobody answers it.
    for _ in 0..ATTEMPTS {
        guest.udp_send(world::PUBLIC_ADDRESS, FIRST_PORT, 9);
    }

    drop(guest);
    let bundle_zone = assigned.bundle().zone().get();
    let released = release(&broker, assigned);
    assert!(released.complete, "{released:?}");
    assert_eq!(super::tracked(Some(bundle_zone)), 0);
    let sent = released.usage.expect("usage").packets_out;
    assert!(sent > u64::from(ATTEMPTS), "only {sent} packets left");
}
