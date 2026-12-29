//! What a one-off run does to a sandbox that already has its id, against a stand-in for `docker`.
//!
//! The stand-in keeps one container in a directory and answers only the calls these launches make.

#![cfg(all(target_os = "linux", target_arch = "x86_64"))]

use std::{fs, os::unix::fs::PermissionsExt as _, path::Path, process::Command};

use soma::{
    BackendFailureKind, Capabilities, CleanupDisposition, DirectCommand, DnsPolicy, EgressPolicy,
    ExecutionLimits, FailurePhase, InstanceId, LaunchMachineRequest, MachineShape, NetworkPolicy,
    OciImage, OperationId, RunFailureKind, RunRequest,
};
use soma_local::{BackendSelection, LocalRuntime, LocalRuntimeConfig};

const HELD: &str = "SOMA_TEST_STAND_IN";
const INSTANCE: &str = "b0000000000000000000000000000001";

const STAND_IN: &str = r#"#!/bin/sh
held="$SOMA_TEST_STAND_IN/container"
case "$1" in
version) echo 1 ;;
pull | start) ;;
image)
    echo '{"Id":"sha256:feed","Os":"linux","Architecture":"amd64","RepoDigests":["one@sha256:0000000000000000000000000000000000000000000000000000000000000000"]}'
    ;;
create)
    if [ -e "$held" ]; then
        echo "Conflict. The container name is already in use" >&2
        exit 1
    fi
    for argument; do
        case "$argument" in com.miosa.soma.launch=*) echo "${argument#*=}" >"$held" ;; esac
    done
    if [ -e "$SOMA_TEST_STAND_IN/late" ]; then exit 1; fi
    ;;
ps)
    [ -e "$held" ] || exit 0
    case "$*" in
    *State*) echo running ;;
    *) echo "name $(cat "$held")" ;;
    esac
    ;;
rm)
    [ -e "$held" ] || exit 0
    rm "$held"
    for name; do :; done
    echo "$name"
    ;;
*) exit 1 ;;
esac
"#;

/// Runs the ignored test `name` with only the stand-in as `docker`, and with a container of a
/// create that failed after it made one when `late`.
fn with_stand_in(name: &str, late: bool) {
    let root = tempfile::tempdir().expect("directory");
    let docker = root.path().join("docker");
    fs::write(&docker, STAND_IN).expect("stand-in");
    fs::set_permissions(&docker, fs::Permissions::from_mode(0o755)).expect("executable");
    if late {
        fs::write(root.path().join("late"), "").expect("late");
    }
    let path = std::env::var("PATH").expect("PATH");
    let ran = Command::new(std::env::current_exe().expect("this test"))
        .args(["--exact", name, "--ignored", "--nocapture"])
        .env(HELD, root.path())
        .env("PATH", format!("{}:{path}", root.path().display()))
        .output()
        .expect("run");
    assert!(
        ran.status.success(),
        "{}{}",
        String::from_utf8_lossy(&ran.stdout),
        String::from_utf8_lossy(&ran.stderr)
    );
}

fn runtime(state: &Path) -> LocalRuntime {
    let config = LocalRuntimeConfig::new(state).with_backend(BackendSelection::Docker);
    LocalRuntime::open(config).expect("runtime")
}

fn run_request(capabilities: Capabilities) -> RunRequest {
    RunRequest::new(
        OperationId::new("02".repeat(16)).expect("operation"),
        InstanceId::new(INSTANCE).expect("instance"),
        OciImage::parse("one").expect("image"),
        MachineShape::new(1, 128, 1_024)
            .expect("shape")
            .with_capabilities(capabilities),
        DirectCommand::new("/bin/true", Vec::<String>::new()).expect("command"),
        ExecutionLimits::new(10_000, 1_024).expect("limits"),
    )
}

#[test]
fn a_run_with_the_id_of_a_running_sandbox_is_refused_and_leaves_it_running() {
    with_stand_in("refused_over_a_running_sandbox", false);
}

#[test]
fn a_run_whose_create_failed_after_it_made_the_container_removes_it() {
    with_stand_in("rolled_back_after_a_late_failure", true);
}

#[test]
#[ignore = "run by the test above it, with a stand-in for docker"]
fn refused_over_a_running_sandbox() {
    let held = std::path::PathBuf::from(std::env::var_os(HELD).expect("stand-in"));
    let mut runtime = runtime(&held.join("state"));
    runtime
        .launch_machine(LaunchMachineRequest::new(
            OperationId::new("01".repeat(16)).expect("operation"),
            InstanceId::new(INSTANCE).expect("instance"),
            OciImage::parse("one").expect("image"),
            MachineShape::new(1, 128, 1_024).expect("shape"),
        ))
        .expect("the sandbox");

    // Docker cannot give a machine the public internet alone, so that run is refused before a
    // container is asked for.
    let internet = NetworkPolicy::new(EgressPolicy::PublicInternet, DnsPolicy::System, Vec::new())
        .expect("policy");
    for (capabilities, kind) in [
        (
            Capabilities::isolated(),
            BackendFailureKind::ResourceConflict,
        ),
        (
            Capabilities::isolated().with_network_policy(internet),
            BackendFailureKind::Unsupported,
        ),
    ] {
        let failure = runtime
            .run(run_request(capabilities))
            .expect_err("the run is refused");

        assert!(held.join("container").exists(), "the sandbox still runs");
        assert_eq!(
            failure.kind(),
            RunFailureKind::Backend {
                phase: FailurePhase::Launch,
                kind,
            }
        );
        assert_eq!(
            failure.receipt().cleanup().machine(),
            CleanupDisposition::NotOwned
        );
    }
}

#[test]
#[ignore = "run by the test above it, with a stand-in for docker"]
fn rolled_back_after_a_late_failure() {
    let held = std::path::PathBuf::from(std::env::var_os(HELD).expect("stand-in"));
    let failure = runtime(&held.join("state"))
        .run(run_request(Capabilities::isolated()))
        .expect_err("the create failed");

    assert!(
        !held.join("container").exists(),
        "its own container is gone"
    );
    assert_eq!(
        failure.kind(),
        RunFailureKind::Backend {
            phase: FailurePhase::Launch,
            kind: BackendFailureKind::GuestFailure,
        }
    );
}
