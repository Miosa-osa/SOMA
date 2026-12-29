//! What the `soma-netd` binary answers before it serves anything.

#[test]
fn version_reports_this_build_and_the_contracts_it_speaks() {
    let protocols = [soma_version::Protocol::new(
        "netd",
        u32::from(soma_netd::PROTOCOL_VERSION),
    )];
    let speaks = soma_version::Speaks {
        api: None,
        protocols: &protocols,
    };
    soma_version::verify_binary(
        std::path::Path::new(env!("CARGO_BIN_EXE_soma-netd")),
        "soma-netd",
        &soma_version::build!(),
        &speaks,
    )
    .unwrap_or_else(|failure| panic!("{failure}"));
}

/// It stops on the first argument it cannot read, so a range it accepts lets it reach the last.
#[cfg(target_os = "linux")]
#[test]
fn a_protected_range_is_an_address_with_or_without_a_length() {
    let refusal = |range: &str| {
        let run = std::process::Command::new(env!("CARGO_BIN_EXE_soma-netd"))
            .args(["--protected-range", range, "--no-such-flag"])
            .output()
            .expect("the binary runs");
        assert!(!run.status.success());
        String::from_utf8(run.stderr).expect("text")
    };
    for range in ["198.51.100.0/24", "2001:db8::/32", "203.0.113.1"] {
        assert!(refusal(range).contains("unknown argument --no-such-flag"));
    }
    assert!(refusal("198.51.100.0/33").contains("--protected-range must be"));
}
