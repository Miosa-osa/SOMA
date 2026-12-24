//! Reservation is exclusive and transactional, and it is not yet reachability.

use std::net::Ipv4Addr;

use soma::TransportProtocol;

use super::*;

const GUEST: Ipv4Addr = Ipv4Addr::new(10, 200, 0, 2);

fn publication(host_port: u16, protocol: TransportProtocol) -> PortPublication {
    PortPublication::new(
        HostBind::loopback_v4(),
        HostPort::from_u16(host_port),
        80,
        protocol,
    )
    .expect("publication")
}

#[test]
fn automatic_ports_resolve_and_fixed_conflicts_roll_back_the_transaction() {
    let automatic = reserve(&[publication(0, TransportProtocol::Tcp)]).expect("automatic");
    let port = automatic[0].host_port();
    assert_ne!(port, 0);
    assert_eq!(describe(&automatic[0]).3, HostPort::Automatic);
    let error = reserve(&[
        publication(0, TransportProtocol::Udp),
        publication(port, TransportProtocol::Tcp),
    ])
    .expect_err("conflict");
    assert_eq!(error, Error::PortUnavailable);
    drop(automatic);
    let again = reserve(&[publication(port, TransportProtocol::Tcp)]).expect("released");
    assert_eq!(again[0].host_port(), port);
    assert_eq!(
        attach_proxy(&again[0]).expect_err("proxy"),
        Error::Unimplemented("ingress proxy attachment")
    );
}

#[test]
fn a_reserved_tcp_port_refuses_a_connection_instead_of_accepting_one_it_cannot_serve() {
    let held = reserve(&[publication(0, TransportProtocol::Tcp)]).expect("reserved");
    let address = std::net::SocketAddr::from((Ipv4Addr::LOCALHOST, held[0].host_port()));
    let refused =
        std::net::TcpStream::connect_timeout(&address, std::time::Duration::from_millis(500));
    assert!(
        refused.is_err(),
        "a reservation must not answer before activation publishes it"
    );
}

#[test]
fn publishing_a_reservation_yields_the_mapping_activation_installs() {
    let held = reserve(&[publication(0, TransportProtocol::Tcp)]).expect("reserved");
    let mapping = publish(&held[0], GUEST).expect("mapping");
    assert_eq!(mapping.host_port(), held[0].host_port());
    assert_eq!(mapping.guest_port(), 80);
    assert!(mapping.binds_loopback());
    assert_eq!(publish_all(&held, GUEST).expect("all"), vec![mapping]);
}

#[test]
fn ipv6_binds_carry_an_explicit_v6only_value_and_cannot_be_translated_yet() {
    let publication = PortPublication::new(
        HostBind::ipv6(std::net::Ipv6Addr::LOCALHOST, true).expect("bind"),
        HostPort::Automatic,
        80,
        TransportProtocol::Tcp,
    )
    .expect("publication");
    let held = reserve(&[publication]).expect("v6");
    assert_eq!(describe(&held[0]).2, Some(true));
    assert_eq!(
        publish(&held[0], GUEST).expect_err("no IPv6 translation"),
        Error::Unimplemented("ingress forwarding for an IPv6 bind")
    );
}

/// What one rule of a translating chain selects by destination, read back from the ruleset.
#[derive(Debug, Eq, PartialEq)]
enum Destination {
    /// One of the host's own addresses, whichever it is.
    HostLocal,
    Address(Ipv4Addr),
    /// No destination constraint: the rule translates traffic to any host on that port.
    Any,
}

fn destination_of(rule: &str) -> Destination {
    let matches = rule.split(" dnat ").next().unwrap_or_default();
    let words: Vec<&str> = matches.split_whitespace().collect();
    for at in 0..words.len() {
        match words[at..] {
            ["fib", "daddr", "type", "local", ..] => return Destination::HostLocal,
            ["ip", "daddr", address, ..] => match address.parse::<Ipv4Addr>() {
                Ok(address) if !address.is_unspecified() => return Destination::Address(address),
                _ => {}
            },
            _ => {}
        }
    }
    Destination::Any
}

/// Every rule of the two chains that translate, with the chain it stands in.
fn translating_rules(ruleset: &str) -> Vec<(&str, &str)> {
    let mut chain = "";
    let mut rules = Vec::new();
    for line in ruleset.lines().map(str::trim) {
        if let Some(name) = line.strip_prefix("chain ") {
            chain = name.trim_end_matches(" {");
        } else if line == "}" {
            chain = "";
        } else if matches!(chain, "prerouting" | "output") && !line.starts_with("type ") {
            rules.push((chain, line));
        }
    }
    rules
}

/// A wildcard publication is followed from the socket that reserves it to the rules that
/// translate it. Matching on its port alone would rewrite every IPv4 connection to that port,
/// the host's own and other sandboxes' connections to unrelated remote services included.
#[test]
fn a_wildcard_publication_translates_only_what_is_addressed_to_the_host() {
    let wildcard = PortPublication::new(
        HostBind::Ipv4 {
            address: Ipv4Addr::UNSPECIFIED,
        },
        HostPort::Automatic,
        80,
        TransportProtocol::Tcp,
    )
    .expect("publication");
    let held = reserve(&[wildcard, publication(0, TransportProtocol::Udp)]).expect("reserved");
    let port = held[0].host_port();
    let mappings = publish_all(&held, GUEST).expect("mappings");
    assert_eq!(mappings[0].bind(), None, "the wildcard is not an address");
    assert_eq!(
        PublishedPort::new(
            Some(Ipv4Addr::UNSPECIFIED),
            port,
            GUEST,
            80,
            TransportProtocol::Tcp
        ),
        mappings[0],
        "the unspecified address never becomes a destination that selects nothing"
    );

    let names = crate::BundleNames::new("0a0b0c0d");
    let ruleset = crate::PublicationRuleset {
        names: &names,
        published: &mappings,
    }
    .render();
    let rules = translating_rules(&ruleset);
    assert_eq!(rules.len(), 4, "two mappings at two hooks: {ruleset}");
    for (chain, rule) in &rules {
        assert_ne!(
            destination_of(rule),
            Destination::Any,
            "a rule in {chain} names no host destination: {rule}"
        );
    }
    let of_wildcard: Vec<Destination> = rules
        .iter()
        .filter(|(_, rule)| rule.contains(&format!("tcp dport {port} ")))
        .map(|(_, rule)| destination_of(rule))
        .collect();
    assert_eq!(
        of_wildcard,
        [Destination::HostLocal, Destination::HostLocal],
        "{ruleset}"
    );
    // The reading itself tells a port-only rule from a constrained one.
    assert_eq!(
        destination_of(&format!("tcp dport {port} dnat ip to 10.200.0.2:80")),
        Destination::Any
    );
    assert_eq!(
        destination_of(&format!(
            "ip daddr 0.0.0.0 tcp dport {port} dnat ip to 10.200.0.2:80"
        )),
        Destination::Any
    );
}
