use super::*;

#[test]
#[allow(clippy::single_range_in_vec_init)]
fn ports_parse_as_singles_and_ranges() {
    assert_eq!(parse_ports("9223"), Some(vec![9223..=9223]));
    assert_eq!(
        parse_ports("9223-9224, 3000 ,8000-8100"),
        Some(vec![9223..=9224, 3000..=3000, 8000..=8100])
    );
}

#[test]
fn unusable_port_lists_are_refused() {
    for bad in [
        "", ",", "0", "0-10", "10-9", "70000", "a", "1-", "-1", "1,,2",
    ] {
        assert_eq!(parse_ports(bad), None, "{bad:?}");
    }
}

#[test]
fn the_default_policy_is_the_browsers_two_ports() {
    let policy = TunnelPolicy::default();
    assert!(policy.permits(9223) && policy.permits(9224));
    assert!(!policy.permits(9222) && !policy.permits(9225));
    assert!(!policy.permits(0) && !policy.permits(22) && !policy.permits(49_983));
}

#[test]
fn the_upgrade_needs_both_headers() {
    assert!(asks_for_upgrade(Some("Upgrade"), Some("soma-tunnel")));
    assert!(asks_for_upgrade(
        Some("keep-alive, Upgrade"),
        Some("SOMA-TUNNEL")
    ));
    assert!(!asks_for_upgrade(Some("keep-alive"), Some("soma-tunnel")));
    assert!(!asks_for_upgrade(Some("Upgrade"), Some("websocket")));
    assert!(!asks_for_upgrade(None, Some("soma-tunnel")));
    assert!(!asks_for_upgrade(Some("Upgrade"), None));
}

#[test]
fn every_failure_has_a_status_a_code_and_a_retry_hint() {
    let cases = [
        (TunnelFailure::NotFound, 404, "machine_not_found", false),
        (
            TunnelFailure::NoNetwork,
            422,
            "sandbox_has_no_network",
            false,
        ),
        (
            TunnelFailure::PortNotAllowed,
            403,
            "port_not_allowed",
            false,
        ),
        (TunnelFailure::Unreachable, 502, "guest_unreachable", true),
        (TunnelFailure::Unavailable, 503, "tunnel_unavailable", true),
    ];
    for (failure, status, code, retryable) in cases {
        let refusal = Refusal::from(failure);
        assert_eq!(
            (refusal.status, refusal.code, refusal.retryable),
            (status, code, retryable)
        );
        assert_eq!(
            refusal.public_code,
            code.to_ascii_uppercase().replace("MACHINE_", "")
        );
    }
    assert_eq!(Refusal::from(Refused::Limit).status, 429);
}
