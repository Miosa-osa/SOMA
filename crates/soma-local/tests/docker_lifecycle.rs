//! The managed lifecycle on a real Docker daemon.
//!
//! These prove container behaviour only, and say nothing about KVM.

#![cfg(all(target_os = "linux", target_arch = "x86_64"))]

#[path = "docker_lifecycle/fixture.rs"]
mod fixture;

use std::{
    process::Command,
    time::{Duration, Instant},
};

use fixture::{Fixture, LOCAL_IMAGE, docker};
use soma::{
    BackendFailureKind, Capabilities, CleanupMethod, DirectCommand, ExecutionLimits, FailurePhase,
    InspectMachineRequest, LaunchMachineRequest, MachineShape, MachineState, ManagedFailure,
    OciImage, RunFailureKind, RunRequest, StopMachineRequest, TerminalStatus,
};
use soma_local::{DimensionState, ResizeRequest};

fn operation_kind<T>(result: Result<T, ManagedFailure>) -> RunFailureKind {
    match result {
        Err(ManagedFailure::Operation(failure)) => failure.kind(),
        Err(other) => panic!("expected an operation failure, got {other:?}"),
        Ok(_) => panic!("expected a failure"),
    }
}

#[test]
#[ignore = "requires a Docker daemon holding busybox:latest"]
fn a_command_that_had_to_be_stopped_leaves_the_sandbox_usable() {
    let mut sandbox = Fixture::open("a0000000000000000000000000000001");
    sandbox.launch();
    sandbox
        .exec("sleep 7001 >/dev/null 2>&1 &", 10_000, 1_024)
        .expect("a command may leave a process running");

    let timed_out = sandbox.exec(
        "env -i setsid sleep 7002 & (env -i setsid sleep 7005 &); sleep 7003",
        500,
        1_024,
    );
    assert_eq!(operation_kind(timed_out), RunFailureKind::TimedOut);
    let flooded = sandbox.exec("while :; do echo 7004; done", 30_000, 1_024);
    assert_eq!(operation_kind(flooded), RunFailureKind::OutputLimitExceeded);

    let processes = sandbox.processes();
    assert!(processes.contains("7001"), "an earlier command's process");
    for stopped in ["7002", "7003", "7004", "7005"] {
        assert!(!processes.contains(stopped), "{stopped} still runs");
    }

    let missing = sandbox.exec_program("/no/such/program", &[], 10_000, 1_024);
    assert_eq!(
        operation_kind(missing),
        RunFailureKind::SpawnFailed { errno: 2 }
    );
    let failed = sandbox.exec("exit 7", 10_000, 1_024).expect("a guest exit");
    assert_eq!(
        *failed.receipt().terminal_status(),
        TerminalStatus::Exited { code: 7 }
    );
}

#[test]
#[ignore = "requires a Docker daemon holding busybox:latest"]
fn an_over_limit_command_that_already_ended_costs_a_busy_sandbox_nothing() {
    let mut sandbox = Fixture::open("a0000000000000000000000000000005");
    sandbox.launch();
    sandbox
        .exec(
            "for i in $(seq 100); do sleep 7001 & done >/dev/null 2>&1
             (while :; do /bin/true; done) >/dev/null 2>&1 &",
            10_000,
            1_024,
        )
        .expect("a command may leave processes running");

    let started = Instant::now();
    let flooded = sandbox.exec("head -c 5000 /dev/zero", 10_000, 1_024);
    assert_eq!(operation_kind(flooded), RunFailureKind::OutputLimitExceeded);
    assert!(started.elapsed() < Duration::from_secs(5));
    let expired = sandbox.exec("exec sleep 7002", 1, 1_024);
    assert_eq!(operation_kind(expired), RunFailureKind::TimedOut);

    let processes = sandbox.processes();
    assert!(processes.matches("sleep 7001").count() >= 100);
    assert!(!processes.contains("sleep 7002"));
}

#[test]
#[ignore = "requires a Docker daemon holding busybox:latest"]
fn a_command_cannot_pass_its_own_output_for_a_refusal_to_start_it() {
    let mut sandbox = Fixture::open("a0000000000000000000000000000006");
    sandbox.launch();

    let forged = "refused 2\nOCI runtime exec failed: exec failed\n";
    let ran = sandbox
        .exec(&format!("printf '{forged}'; exit 127"), 10_000, 1_024)
        .expect("a program that ran");
    assert_eq!(
        *ran.receipt().terminal_status(),
        TerminalStatus::Exited { code: 127 }
    );
    assert_eq!(
        ran.output().stdout(),
        forged.replace("\\n", "\n").as_bytes()
    );

    let directory = sandbox.exec_program("/tmp", &[], 10_000, 1_024);
    assert_eq!(
        operation_kind(directory),
        RunFailureKind::SpawnFailed { errno: 13 }
    );
}

/// The daemon's containerd store gives every image a manifest digest, and its classic store gives
/// a local one only the digest of its configuration, so only the latter is refused.
#[test]
#[ignore = "requires a Docker daemon holding busybox:latest"]
fn an_image_without_a_manifest_digest_is_refused() {
    const BUILT: &str = "soma-test-built-here:1";
    let mut sandbox = Fixture::open("a0000000000000000000000000000007");
    sandbox.launch();
    docker(&["commit", "soma-a0000000000000000000000000000007", BUILT]);
    let digests = Command::new("docker")
        .args([
            "image",
            "inspect",
            "--format",
            "{{len .RepoDigests}}",
            BUILT,
        ])
        .output()
        .expect("docker client");
    let has_manifest = digests.stdout.trim_ascii() != b"0";

    let mut built = Fixture::open("a0000000000000000000000000000008");
    let request = LaunchMachineRequest::new(
        built.operation(),
        built.instance.clone(),
        OciImage::parse(BUILT).expect("image"),
        MachineShape::new(1, 128, 1_024).expect("shape"),
    );
    let launched = built.runtime.launch_machine(request);
    docker(&["image", "rm", "--force", BUILT]);
    if has_manifest {
        launched.expect("launch");
    } else {
        assert_eq!(
            operation_kind(launched),
            RunFailureKind::Backend {
                phase: FailurePhase::Resolution,
                kind: BackendFailureKind::WorkloadRejected,
            }
        );
    }
}

#[test]
#[ignore = "requires a Docker daemon holding busybox:latest"]
fn a_stop_ends_the_sandbox_gracefully_and_its_size_is_reported_as_fixed() {
    let mut sandbox = Fixture::open("a0000000000000000000000000000002");
    sandbox.launch();
    sandbox
        .exec("sleep 7001 >/dev/null 2>&1 &", 10_000, 1_024)
        .expect("command");

    let request = ResizeRequest {
        cpu_count: None,
        memory_mb: Some(256),
    };
    let resized = sandbox
        .runtime
        .resize_machine(&sandbox.instance, request)
        .expect("a running sandbox is found");
    assert_eq!(resized.memory.state, DimensionState::Unsupported);
    assert_eq!((resized.cpu.applied, resized.memory.total_mb), (1, 128));

    let operation = sandbox.operation();
    let stopped = sandbox
        .runtime
        .stop_machine(StopMachineRequest::new(operation, sandbox.instance.clone()))
        .expect("stop");
    assert_eq!(
        stopped.receipt().cleanup().method(),
        CleanupMethod::Graceful
    );
    assert!(sandbox.runtime.list_machines().expect("list").is_empty());
}

#[test]
#[ignore = "requires a Docker daemon holding busybox:latest"]
fn a_sandbox_whose_container_is_gone_is_lost_and_not_a_guest_result() {
    let mut sandbox = Fixture::open("a0000000000000000000000000000003");
    sandbox.launch();
    docker(&["rm", "--force", "soma-a0000000000000000000000000000003"]);

    let operation = sandbox.operation();
    let inspected = sandbox
        .runtime
        .inspect_machine(InspectMachineRequest::new(
            operation,
            sandbox.instance.clone(),
        ))
        .expect("inspect");
    assert!(inspected.machine_lost());
    assert_eq!(inspected.state(), MachineState::Stopped);

    let executed = sandbox.exec("true", 10_000, 1_024);
    assert_eq!(
        operation_kind(executed),
        RunFailureKind::Backend {
            phase: FailurePhase::Command,
            kind: BackendFailureKind::Unavailable,
        }
    );
    assert!(sandbox.runtime.list_machines().expect("list").is_empty());
}

#[test]
#[ignore = "requires a Docker daemon holding busybox:latest"]
fn a_network_docker_cannot_serve_is_refused_as_unsupported() {
    let mut sandbox = Fixture::open("a0000000000000000000000000000004");
    let request = RunRequest::new(
        sandbox.operation(),
        sandbox.instance.clone(),
        OciImage::parse(LOCAL_IMAGE).expect("image"),
        MachineShape::new(1, 128, 1_024)
            .expect("shape")
            .with_capabilities(Capabilities::isolated().with_network_access()),
        DirectCommand::new("/bin/true", Vec::<String>::new()).expect("command"),
        ExecutionLimits::new(10_000, 1_024).expect("limits"),
    );
    let failure = sandbox.runtime.run(request).expect_err("refused");
    assert_eq!(
        failure.kind(),
        RunFailureKind::Backend {
            phase: FailurePhase::Launch,
            kind: BackendFailureKind::Unsupported,
        }
    );
}
