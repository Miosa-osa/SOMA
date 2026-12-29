//! A sandbox's network record ends with the sandbox, however the sandbox ends.

use std::{
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};

use soma::{BackendFailureKind, ManagedFailure};

use crate::runner::{ids::SandboxId, sandboxes::TOMBSTONE_RETENTION};

use super::{
    super::flow_tests::{Engine, call, created_id, runner},
    open,
};

/// A launch that fails after an early answer leaves a tombstone and never reaches a destroy, so
/// nothing on its way out forgets the network record the create made. That record must go when
/// the tombstone does; kept for the life of the runner, every such create would leak one entry.
#[tokio::test]
async fn a_windowed_create_whose_early_launch_fails_is_forgotten_with_its_tombstone() {
    let engine = Arc::new(Engine::default());
    let (release, gate) = mpsc::channel();
    *engine.launch_gate.lock().expect("gate") = Some(gate);
    *engine.launch_refusal.lock().expect("refusal") =
        Some(ManagedFailure::Backend(BackendFailureKind::Unavailable));
    let runner = runner(&engine, r#""*""#, "null");

    let created = call(
        &runner,
        http::Method::POST,
        "/api/v1/sandboxes",
        r#"{"wait_ready":false,"network":{"egress":"denied","windowed":true}}"#,
    )
    .await;
    assert_eq!(created.status, 201, "the early answer is this create's own");
    let id = SandboxId::parse(&created_id(&created)).expect("a sandbox id");
    assert!(
        runner.windows.is_windowed(&id),
        "the create recorded its network"
    );

    release.send(()).expect("the launch runs and fails");
    // The next call waits for the launch and reads its failure: the record is a tombstone now.
    let failed = call(
        &runner,
        http::Method::POST,
        &format!("/api/v1/sandboxes/{id}/exec"),
        r#"{"command":"false"}"#,
    )
    .await;
    assert_eq!(failed.status, 503);

    // The tombstone goes once its retention has passed, as the reaper's sweep does it.
    runner
        .sandboxes()
        .sweep(Instant::now() + TOMBSTONE_RETENTION);
    assert!(!runner.sandboxes().holds(&id), "the tombstone is gone");
    runner.reap().await;
    assert!(
        runner.windows.base(&id).is_none(),
        "the network record outlived its sandbox"
    );
}

/// A client can go away while the sandbox's host still works on what it asked for. The sandbox
/// was then let go of with the request, and could be ended as idle under the change.
#[tokio::test]
async fn a_sandbox_is_held_until_the_call_on_it_ends_and_not_its_request() {
    let engine = Arc::new(Engine::default());
    let runner = runner(&engine, r#""*""#, "null");
    let created = call(
        &runner,
        http::Method::POST,
        "/api/v1/sandboxes",
        r#"{"timeout_sec":3600,"idle_timeout_sec":60,"network":{"egress":"denied","windowed":true}}"#,
    )
    .await;
    let id = created_id(&created);
    let instance = SandboxId::parse(&id).expect("id").instance_id();
    let host = instance.expect("instance").as_str().to_owned();
    let hosts = || engine.egress_hosts.lock().expect("hosts");
    let asked_before = hosts().asked.len();
    hosts().silent.insert(host);
    let asked = || async {
        while hosts().asked.len() == asked_before {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    };
    let idle = || {
        let later = Instant::now() + Duration::from_secs(600);
        let claimed = runner.sandboxes().claim_expired(later, |_| None);
        !claimed.is_empty()
    };

    tokio::select! {
        _ = open(&runner, &id, "w1", 60_000) => panic!("the host has not answered"),
        () = asked() => {}
    }
    let ended_under_the_call = idle();
    // Let go first: a failed assertion would otherwise wait for a host nothing releases.
    hosts().silent.clear();
    assert!(!ended_under_the_call, "the host is still at work on it");
    let deadline = Instant::now() + Duration::from_secs(10);
    while !idle() {
        assert!(Instant::now() < deadline, "the hold outlived the call");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}
