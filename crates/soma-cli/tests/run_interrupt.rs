//! Ctrl-C and a termination request while `soma run` waits for its command.

#![cfg(target_os = "linux")]

use std::{
    fs,
    os::unix::fs::PermissionsExt as _,
    path::PathBuf,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

const INSTANCE_ID: &str = "22222222222222222222222222222222";

/// Stands in for the client of a daemon, and keeps one line for each call it was given.
const DOCKER: &str = r#"#!/bin/sh
echo "$*" >> "$SOMA_TEST_LOG"
case "$1" in
    version) echo 1 ;;
    image) echo '{"Id":"sha256:00","Os":"linux","Architecture":"'"$SOMA_TEST_ARCH"'","RepoDigests":["x@sha256:0000000000000000000000000000000000000000000000000000000000000000"]}' ;;
    exec) echo "started 1"; exec sleep 60 ;;
    rm) sleep "${SOMA_TEST_REMOVAL:-0}"; echo "removed $4" >> "$SOMA_TEST_LOG"; echo "$4" ;;
esac
"#;

/// Sends `signals` to a run started by a shell that first ran `setup`, `apart` after each other.
fn interrupted_by(setup: &str, signals: &[&str], apart: Duration) -> (Option<i32>, String) {
    let root: PathBuf = std::env::temp_dir().join(format!(
        "soma-run-interrupt-{}-{}-{}",
        std::process::id(),
        signals.concat(),
        setup.len()
    ));
    fs::create_dir_all(&root).expect("root");
    let client = root.join("docker");
    fs::write(&client, DOCKER).expect("client");
    fs::set_permissions(&client, fs::Permissions::from_mode(0o755)).expect("mode");
    let log = root.join("log");
    let path = format!(
        "{}:{}",
        root.display(),
        std::env::var("PATH").expect("PATH")
    );
    let architecture = if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        "amd64"
    };
    let mut soma = Command::new("sh")
        .args(["-c", format!("{setup}\nexec \"$@\"").as_str(), "sh"])
        .arg(env!("CARGO_BIN_EXE_soma"))
        .args(["--backend", "docker", "--state-root"])
        .arg(root.join("state"))
        .args(["run", "--instance-id", INSTANCE_ID, "node:22", "--"])
        .args(["/bin/sleep", "60"])
        .env("PATH", path)
        .env("SOMA_TEST_LOG", &log)
        .env("SOMA_TEST_ARCH", architecture)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("soma");
    let calls = || fs::read_to_string(&log).unwrap_or_default();
    let started = Instant::now();
    while !calls().contains("exec soma-") {
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "the command never started: {}",
            calls()
        );
        thread::sleep(Duration::from_millis(10));
    }
    // From one shell, so that nothing has to be started between two that come together.
    let pause = if apart.is_zero() {
        "; ".to_owned()
    } else {
        format!("; sleep {}; ", apart.as_secs())
    };
    let sent: Vec<String> = signals
        .iter()
        .map(|signal| format!("kill {signal} {}", soma.id()))
        .collect();
    let killed = Command::new("sh")
        .args(["-c", &sent.join(&pause)])
        .status()
        .expect("kill");
    assert!(killed.success());
    let status = soma.wait().expect("soma ends");
    assert!(
        started.elapsed() < Duration::from_secs(30),
        "it waited for the command"
    );
    let calls = calls();
    fs::remove_dir_all(&root).expect("clean");
    (status.code(), calls)
}

/// The container was left running, with nothing that named it.
#[test]
fn an_interrupted_run_removes_its_container_before_it_ends() {
    for (signal, code) in [("-INT", 130), ("-TERM", 143)] {
        let (status, calls) = interrupted_by("", &[signal], Duration::ZERO);
        assert!(
            calls.contains(&format!("rm --force --volumes soma-{INSTANCE_ID}")),
            "{signal}: {calls}"
        );
        assert_eq!(status, Some(code), "{signal}");
    }
}

/// A shell has the commands its script leaves in the background ignore Ctrl-C.
#[test]
fn a_run_started_with_the_interrupt_ignored_goes_on_after_one() {
    let (status, calls) = interrupted_by("trap '' INT", &["-INT", "-TERM"], Duration::from_secs(1));
    assert!(
        calls.contains(&format!("rm --force --volumes soma-{INSTANCE_ID}")),
        "{calls}"
    );
    assert_eq!(status, Some(143), "the interrupt ended it");
}

/// `timeout` signals the run and then its process group, so one request arrives twice.
#[test]
fn a_request_that_arrives_as_two_signals_still_removes_the_container() {
    // The removal takes a moment, so the second signal comes before it is done.
    let (status, calls) = interrupted_by(
        "export SOMA_TEST_REMOVAL=0.4",
        &["-TERM", "-INT"],
        Duration::ZERO,
    );
    assert!(
        calls.contains(&format!("removed soma-{INSTANCE_ID}")),
        "the second signal ended it: {calls}"
    );
    // Two that come together are handled in either order.
    assert!(matches!(status, Some(130 | 143)), "{status:?}");
}

/// A second Ctrl-C, or a wrapper that signals again after a while, ended the run in the middle of
/// its removal and left the container.
#[test]
fn a_later_second_request_does_not_cut_the_removal_short() {
    let (status, calls) = interrupted_by(
        "export SOMA_TEST_REMOVAL=3",
        &["-TERM", "-INT"],
        Duration::from_secs(1),
    );
    assert!(
        calls.contains(&format!("removed soma-{INSTANCE_ID}")),
        "the second signal ended it: {calls}"
    );
    assert_eq!(status, Some(143), "the first request says how it ended");
}
