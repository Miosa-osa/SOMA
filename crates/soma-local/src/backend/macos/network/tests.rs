use std::net::{IpAddr, Ipv4Addr, TcpListener};

use soma::{
    BackendFailureKind, DnsPolicy, EgressPolicy, GuestAddressIntent, HostBind, HostPort,
    Ipv4AddressIntent, Ipv6AddressIntent, NetworkPolicy, NetworkProfileId, NetworkProfileSelector,
    PortPublication, ProfileRevision, ProxyPolicy, ProxyProfileSelector, TransportProtocol,
};

use super::{effective_publications, prepare};

#[test]
fn secure_and_runtime_defaults_are_supported() {
    assert!(prepare(&NetworkPolicy::isolated()).is_ok());
    assert!(prepare(&NetworkPolicy::runtime_default()).is_ok());
}

#[test]
fn named_network_profile_fails_closed() {
    let profile = NetworkProfileSelector::named(
        NetworkProfileId::parse("restricted-egress").expect("profile ID"),
        ProfileRevision::parse(format!("sha256:{}", "a".repeat(64))).expect("revision"),
    );
    let policy = explicit_policy(
        profile,
        ProxyPolicy::disabled(),
        Ipv4Addr::new(192, 0, 2, 10),
    );

    assert_eq!(
        prepare(&policy).err(),
        Some(BackendFailureKind::Unsupported)
    );
}

#[test]
fn exact_guest_address_fails_closed() {
    let policy = explicit_policy(
        NetworkProfileSelector::operator_default(),
        ProxyPolicy::disabled(),
        Ipv4Addr::new(192, 0, 2, 10),
    );

    assert_eq!(
        prepare(&policy).err(),
        Some(BackendFailureKind::Unsupported)
    );
}

#[test]
fn required_proxy_fails_closed() {
    let addresses = GuestAddressIntent::new(
        Ipv4AddressIntent::allocated(),
        Ipv6AddressIntent::disabled(),
    )
    .expect("address intent");
    let policy = NetworkPolicy::from_intent(
        NetworkProfileSelector::operator_default(),
        addresses,
        ProxyPolicy::required(ProxyProfileSelector::operator_default()),
        EgressPolicy::PublicInternet,
        DnsPolicy::System,
        Vec::new(),
    )
    .expect("proxy policy");

    assert_eq!(
        prepare(&policy).err(),
        Some(BackendFailureKind::Unsupported)
    );
}

/// A launch whose automatic host ports were not given out in the order the policy lists them was
/// refused as one that publishes other ports than it asked for.
#[test]
fn the_expected_publications_are_in_the_order_an_inspection_lists_them() {
    // The policy lists an automatic port first, and it is given one above this one.
    let fixed = (20_000..30_000)
        .find(|port| TcpListener::bind((Ipv4Addr::LOCALHOST, *port)).is_ok())
        .expect("a free port below the automatic ones");
    let publish = |port, guest_port| {
        PortPublication::new(
            HostBind::loopback_v4(),
            HostPort::from_u16(port),
            guest_port,
            TransportProtocol::Tcp,
        )
        .expect("publication")
    };
    let policy = NetworkPolicy::new(
        EgressPolicy::Unrestricted,
        DnsPolicy::custom(vec![IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1))]).expect("DNS"),
        vec![publish(0, 3_000), publish(fixed, 3_001)],
    )
    .expect("policy");

    let prepared = prepare(&policy).expect("prepared");
    let inspected = effective_publications(prepared.configuration().published_ports());

    let expected = prepared.begin_activation();
    assert_eq!(expected.publications()[0].host_port().get(), fixed);
    assert_eq!(Ok(expected.publications().to_vec()), inspected);
}

fn explicit_policy(
    profile: NetworkProfileSelector,
    proxy: ProxyPolicy,
    address: Ipv4Addr,
) -> NetworkPolicy {
    let addresses = GuestAddressIntent::new(
        Ipv4AddressIntent::requested(address).expect("requested address"),
        Ipv6AddressIntent::disabled(),
    )
    .expect("address intent");
    NetworkPolicy::from_intent(
        profile,
        addresses,
        proxy,
        EgressPolicy::Unrestricted,
        DnsPolicy::custom(vec![IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1))]).expect("DNS"),
        Vec::new(),
    )
    .expect("network policy")
}
