//! What a person is told when a run fails and its sandbox may still be there.

#![cfg(unix)]

use std::{fs, os::unix::fs::PermissionsExt as _, process::Command};

const INSTANCE: &str = "0123456789abcdef0123456789abcdef";

/// A `docker` whose `create` makes the container and fails, and that can then not remove it.
const STAND_IN: &str = r#"#!/bin/sh
held="${0%/*}/held"
case "$1" in
version) echo 1 ;;
pull) ;;
image)
    echo "{\"Id\":\"sha256:feed\",\"Os\":\"linux\",\"Architecture\":\"$SOMA_TEST_ARCH\",\"RepoDigests\":[\"one@sha256:0000000000000000000000000000000000000000000000000000000000000000\"]}"
    ;;
create)
    for argument; do
        case "$argument" in com.miosa.soma.launch=*) echo "${argument#*=}" >"$held" ;; esac
    done
    exit 1
    ;;
ps)
    case "$*" in
    *State*) echo running ;;
    *) echo "name $(cat "$held")" ;;
    esac
    ;;
*) exit 1 ;;
esac
"#;

#[test]
fn a_run_that_failed_and_could_not_be_cleaned_up_names_its_sandbox() {
    let root = std::env::temp_dir().join(format!("soma-cli-left-{}", std::process::id()));
    fs::create_dir_all(&root).expect("directory");
    let docker = root.join("docker");
    fs::write(&docker, STAND_IN).expect("docker");
    fs::set_permissions(&docker, fs::Permissions::from_mode(0o755)).expect("executable");
    let architecture = if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        "amd64"
    };
    let path = std::env::var("PATH").expect("PATH");
    let human = Command::new(env!("CARGO_BIN_EXE_soma"))
        .args(["--backend", "docker", "--state-root"])
        .arg(root.join("state"))
        .args([
            "run",
            "--instance-id",
            INSTANCE,
            "alpine:3",
            "--",
            "/bin/true",
        ])
        .env("PATH", format!("{}:{path}", root.display()))
        .env("SOMA_TEST_ARCH", architecture)
        .output()
        .expect("execute soma");
    let _ = fs::remove_dir_all(&root);

    let told = String::from_utf8(human.stderr).expect("UTF-8");
    assert!(told.starts_with("soma: cleanup_incomplete: "), "{told}");
    assert!(
        told.ends_with(&format!(" (instance {INSTANCE})\n")),
        "{told}"
    );
}
