use std::process::{Command, Output};

use serde_json::Value;

fn soma(arguments: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_soma"))
        .args(arguments)
        .output()
        .expect("execute soma")
}

fn json(output: &Output) -> Value {
    serde_json::from_slice(&output.stdout).expect("valid JSON response")
}

#[test]
fn version_reports_the_alpha_contract_and_names_the_lifecycles_this_binary_carries() {
    let output = soma(&["--format", "json", "version"]);

    assert_eq!(output.status.code(), Some(0));
    assert!(output.stderr.is_empty());
    let response = json(&output);
    assert_eq!(response["schema"], "soma.cli.v1");
    assert_eq!(response["command"], "version");
    assert_eq!(response["result"]["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(response["result"]["production_ready"], false);
    let kvm = if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        "compiled"
    } else {
        "unavailable"
    };
    assert_eq!(response["result"]["native_kvm_lifecycle"], kvm);
    assert!(response["receipt"].is_null());
}

/// The runtime starts a machine host by running this binary with the one word `machine-host`.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[test]
fn the_binary_becomes_a_machine_host_the_way_the_runtime_starts_one() {
    let output = soma(&["machine-host"]);

    // It got as far as reading its launch, which this input does not carry, and printed no usage.
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert!(output.stderr.is_empty());
}

#[test]
fn parser_failures_are_machine_readable_without_echoing_values() {
    let secret = "private-image-that-must-not-echo";
    let output = soma(&[
        "--format",
        "json",
        "run",
        secret,
        "--instance-id",
        "not-an-instance-id",
    ]);

    assert_eq!(output.status.code(), Some(2));
    let rendered = String::from_utf8(output.stdout).expect("UTF-8 output");
    assert!(!rendered.contains(secret));
    let response: Value = serde_json::from_str(&rendered).expect("JSON");
    assert_eq!(response["error"]["code"], "usage");
}

#[test]
fn explicit_kvm_refusal_distinguishes_unsupported_targets_from_unprepared_hosts() {
    let output = soma(&[
        "--format",
        "json",
        "--backend",
        "kvm",
        "run",
        "node:22",
        "--",
        "/usr/local/bin/node",
        "--version",
    ]);
    let response = json(&output);

    assert!(response["result"].is_null());
    if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        // The KVM lifecycle exists on this target, but the host has prepared no Generation.
        assert_eq!(output.status.code(), Some(76));
        assert_eq!(response["error"]["code"], "backend_unavailable");
    } else {
        assert_eq!(output.status.code(), Some(78));
        assert_eq!(response["error"]["code"], "unsupported_backend");
    }
}

#[test]
fn the_version_flag_reports_this_build_and_the_protocols_it_speaks() {
    let speaks = soma_version::Speaks {
        api: None,
        protocols: soma_local::PROTOCOLS,
    };
    soma_version::verify_binary(
        std::path::Path::new(env!("CARGO_BIN_EXE_soma")),
        "soma",
        &soma_version::build!(),
        &speaks,
    )
    .unwrap_or_else(|failure| panic!("{failure}"));
}
