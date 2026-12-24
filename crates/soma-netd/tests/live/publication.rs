//! The live proof that a published port is reachable only between activation and release.
//!
//! The intent used here denies egress and DNS, so the only thing that can carry a packet to
//! the guest is the publication itself. The same host endpoint is probed three times, from
//! outside the broker, with nothing but an ordinary TCP connect: once while the bundle is
//! merely assigned, once after activation, and once after release.

use std::{
    net::{Ipv4Addr, SocketAddr, TcpStream},
    path::Path,
    process::Command,
    time::Duration,
};

use soma::{
    DnsPolicy, EgressPolicy, HostBind, HostPort, NetworkPolicy, PortPublication, TransportProtocol,
};
use soma_netd::{NetNamespace, NetworkIntent, StepResult, activate, broker_owner, release};

use super::{
    checks::{PROBE, transfer_tap},
    frames::SynOutcome,
    session::{self},
    world::{self, World},
};

/// The guest port the stand-in answers on.
const SERVICE: u16 = 80;

/// The bound wait for one connection attempt.
///
/// A refusal is immediate, and a success costs one translated round trip plus, on the first
/// attempt, the sandbox kernel's neighbour lookup, so this is generous rather than tight.
const CONNECT: Duration = Duration::from_secs(3);

/// Runs the whole reachability sequence for one loopback TCP publication.
pub fn reachable_only_after_activation() {
    let state = tempfile::tempdir().expect("state dir");
    let broker = super::broker(state.path(), 16);
    let policy = NetworkPolicy::new(
        EgressPolicy::Denied,
        DnsPolicy::Denied,
        vec![PortPublication::loopback_tcp(SERVICE).expect("publication")],
    )
    .expect("policy");
    let intent = NetworkIntent::admit(&policy, broker.profile()).expect("admitted");

    let (bundle, instance, operation) = super::ids(0xe1);
    let sterile = broker.prepare(bundle).expect("prepare");
    let mut assigned = broker
        .assign(sterile, instance, operation, &intent, (7, broker_owner()))
        .map_err(|failure| failure.error)
        .expect("assign");
    let published = assigned.published();
    assert_eq!(published.len(), 1, "one mapping per publication");
    let endpoint = SocketAddr::from((Ipv4Addr::LOCALHOST, published[0].host_port()));
    assert_eq!(published[0].guest_port(), SERVICE);
    assert!(
        !publication_tables().contains(&table_name(bundle)),
        "an assigned bundle installs no translation"
    );
    assert!(
        TcpStream::connect_timeout(&endpoint, CONNECT).is_err(),
        "a reserved but unactivated publication must refuse the connection"
    );

    let mut guest = transfer_tap(&assigned);
    let host = session::repaired(*instance.as_bytes(), *operation.as_bytes());
    let receipt = session::mint(&host, &assigned);
    let evidence = activate(&mut assigned, &receipt).expect("activate");
    assert_eq!(
        evidence.published.len(),
        1,
        "activation must report the mapping it installed: {evidence:?}"
    );
    assert!(
        publication_tables().contains(&table_name(bundle)),
        "activation installs the publication table"
    );
    // The stand-in announces itself first so the sandbox kernel already holds its address,
    // which keeps the first translated packet from waiting on a neighbour lookup.
    assert!(
        guest.resolve_gateway(CONNECT).is_some(),
        "gateway ARP after activation"
    );
    let client = std::thread::spawn(move || TcpStream::connect_timeout(&endpoint, CONNECT));
    let source = guest.accept_syn(SERVICE, CONNECT);
    let connected = client.join().expect("client thread");
    assert_eq!(
        source,
        Some(transit_host(&assigned)),
        "the client's source must reach the guest translated into the bundle's transit address"
    );
    assert!(
        connected.is_ok(),
        "the published port must be reachable after activation: {connected:?}"
    );
    drop(connected);
    drop(guest);

    let released = release(&broker, assigned);
    assert_eq!(
        released.published,
        StepResult::Removed,
        "release must remove the publication table it installed: {released:?}"
    );
    assert!(released.complete && released.ledger, "{released:?}");
    assert!(
        !publication_tables().contains(&table_name(bundle)),
        "no translation may outlive the Instance"
    );
    assert!(
        TcpStream::connect_timeout(&endpoint, CONNECT).is_err(),
        "a released publication must be unreachable again"
    );
}

/// Returns the host end of the bundle's transit pair, which is what the masquerade rewrites
/// every published client's source into.
fn transit_host(assigned: &soma_netd::Assigned) -> Ipv4Addr {
    assigned.bundle().leases().transit.host()
}

fn table_name(bundle: soma_netd::BundleId) -> String {
    format!("somap_{}", bundle.short_hex())
}

/// Lists the publication tables the kernel holds, read through the pinned tool rather than
/// through the broker, so the proof does not depend on the code under test.
fn publication_tables() -> Vec<String> {
    let output = Command::new("/usr/sbin/nft")
        .args(["list", "tables"])
        .output()
        .expect("nft binary");
    String::from_utf8_lossy(&output.stdout)
        .split_whitespace()
        .filter(|word| word.starts_with("somap_"))
        .map(ToOwned::to_owned)
        .collect()
}

/// A private network of the host beside its uplink, with one client on it.
const LAN_HOST: Ipv4Addr = Ipv4Addr::new(192, 168, 77, 1);
const LAN_CLIENT: Ipv4Addr = Ipv4Addr::new(192, 168, 77, 2);

/// A client whose address the protected set covers is answered, and the guest still cannot open
/// a connection to that client.
#[test]
#[ignore = "requires CAP_NET_ADMIN inside the pinned privileged container"]
fn a_published_port_answers_a_client_on_a_private_network() {
    super::require_privilege();
    let _world = World::build();
    for args in [
        "link add lan0 type veth peer name l0 netns soma-world",
        "addr add 192.168.77.1/24 dev lan0",
        "link set lan0 up",
        "-n soma-world addr add 192.168.77.2/24 dev l0",
        "-n soma-world link set l0 up",
    ] {
        run("/usr/sbin/ip", args);
    }
    let state = tempfile::tempdir().expect("state dir");
    let broker = super::broker(state.path(), 16);
    let publication = PortPublication::new(
        HostBind::new(Ipv4Addr::UNSPECIFIED.into()).expect("bind"),
        HostPort::Automatic,
        SERVICE,
        TransportProtocol::Tcp,
    )
    .expect("publication");
    let policy = NetworkPolicy::new(
        EgressPolicy::PublicInternet,
        DnsPolicy::System,
        vec![publication],
    )
    .expect("policy");
    let intent = NetworkIntent::admit(&policy, broker.profile()).expect("admitted");
    let (bundle, instance, operation) = super::ids(0xe5);
    let sterile = broker.prepare(bundle).expect("prepare");
    let mut assigned = broker
        .assign(sterile, instance, operation, &intent, (7, broker_owner()))
        .map_err(|failure| failure.error)
        .expect("assign");
    let endpoint = SocketAddr::from((LAN_HOST, assigned.published()[0].host_port()));
    let mut guest = transfer_tap(&assigned);
    let host = session::repaired(*instance.as_bytes(), *operation.as_bytes());
    let receipt = session::mint(&host, &assigned);
    activate(&mut assigned, &receipt).expect("activate");
    assert!(guest.resolve_gateway(CONNECT).is_some(), "gateway ARP");

    let client = std::thread::spawn(move || {
        NetNamespace::open(Path::new("/var/run/netns/soma-world"))
            .and_then(|world| world.within(|| Ok(TcpStream::connect_timeout(&endpoint, CONNECT))))
            .expect("the client's namespace")
    });
    assert!(guest.accept_syn(SERVICE, CONNECT).is_some());
    let connected = client.join().expect("client thread");
    assert!(connected.is_ok(), "the client is answered: {connected:?}");

    // With the sandbox's own table gone only the host's stands between the guest and the client,
    // whose kernel would refuse the connection aloud, as it does for the host itself.
    assigned
        .bundle()
        .namespace()
        .within(|| {
            let table = format!("delete table inet soma_{}", bundle.short_hex());
            run("/usr/sbin/nft", &table);
            Ok(())
        })
        .expect("the sandbox table is removed");
    assert_eq!(
        guest.tcp_syn(world::PUBLIC_ADDRESS, world::PUBLIC_PORT, PROBE),
        SynOutcome::SynAck,
        "the guest's packets reach the host table"
    );
    let refused = TcpStream::connect_timeout(&(LAN_CLIENT, SERVICE).into(), PROBE);
    assert_eq!(
        refused.expect_err("nothing listens there").kind(),
        std::io::ErrorKind::ConnectionRefused
    );
    assert_eq!(
        guest.tcp_syn(LAN_CLIENT, SERVICE, PROBE),
        SynOutcome::Silence,
        "a connection the guest opens to a private address is dropped by the host"
    );
    drop(connected);
    drop(guest);
    let _released = release(&broker, assigned);
    run("/usr/sbin/ip", "link del lan0");
}

/// Runs one tool with space-separated arguments and requires that it succeeds.
fn run(tool: &str, args: &str) {
    let output = Command::new(tool)
        .args(args.split(' '))
        .output()
        .expect("the tool runs");
    assert!(output.status.success(), "{tool} {args}: {output:?}");
}
