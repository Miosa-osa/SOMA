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
    rm) echo "$4" ;;
esac
"#;

/// Sends `signals` to a run started by a shell that first ran `setup`, a second after each other.
fn interrupted_by(setup: &str, signals: &[&str]) -> (Option<i32>, String) {
    let root: PathBuf = std::env::temp_dir().join(format!(
        "soma-run-interrupt-{}-{}",
        std::process::id(),
        signals.concat()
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
    for (sent, &signal) in signals.iter().enumerate() {
        if sent > 0 {
            thread::sleep(Duration::from_secs(1));
        }
        let killed = Command::new("kill")
            .args([signal, &soma.id().to_string()])
            .status()
            .expect("kill");
        assert!(killed.success());
    }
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
        let (status, calls) = interrupted_by("", &[signal]);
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
    let (status, calls) = interrupted_by("trap '' INT", &["-INT", "-TERM"]);
    assert!(
        calls.contains(&format!("rm --force --volumes soma-{INSTANCE_ID}")),
        "{calls}"
    );
    assert_eq!(status, Some(143), "the interrupt ended it");
}
