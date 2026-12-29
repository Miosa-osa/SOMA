//! The live proof that one guest cannot fill the connection table it shares with the host, and
//! that a bundle which left thousands of tracked flows is still given back whole.

use std::time::{Duration, Instant};

use soma_netd::{
    ConnectPorts, EgressClass, GATEWAY_PING_BURST, GATEWAY_PINGS_PER_SECOND, NEW_CONNECTION_BURST,
    NEW_CONNECTIONS_PER_SECOND, release,
};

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

/// The answered pings are one `established` flow, which the replies to the broker's own
/// connections are admitted by, so the limit must hold with those admitted too.
#[test]
#[ignore = "requires CAP_NET_ADMIN inside the pinned privileged container"]
fn a_guest_pings_its_gateway_no_faster_than_its_rate() {
    live::require_privilege();
    let _world = world::World::build();
    let state = tempfile::tempdir().expect("state dir");
    let ports = ConnectPorts::new(&[80..=80, 443..=443]).expect("ports");
    let broker = live::broker(state.path(), 16).with_connect_ports(ports);
    let (assigned, mut guest) = bring_up(&broker, 0xe6, true);
    let gateway = assigned.launch().gateway().into();

    let started = Instant::now();
    let answered = (0..4 * GATEWAY_PING_BURST)
        .filter(|_| guest.ping(gateway, Duration::from_millis(20)))
        .count();

    let seconds = u32::try_from(started.elapsed().as_secs() + 1).expect("seconds");
    let most = GATEWAY_PING_BURST + GATEWAY_PINGS_PER_SECOND * seconds;
    assert!(answered > 0, "a ping within the limit is answered");
    assert!(answered <= most as usize, "{answered} were answered");
    drop(guest);
    assert!(release(&broker, assigned).complete);
}
