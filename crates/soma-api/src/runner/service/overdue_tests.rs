//! A sandbox past its hard deadline that the reaper has not reached yet.

use std::{
    sync::{Arc, atomic::Ordering},
    time::Duration,
};

use super::{
    super::{
        RunnerResponse,
        flow_tests::{Engine, body_of, call, runner},
    },
    id_of,
};

/// An overdue sandbox is still recorded, so nothing may take it for one this runner lost: it is
/// not found to an extend, to a restore of it and to a fork onto it, and none of them revives it.
/// One a destroy has claimed before its deadline is busy to the restore and the fork, and neither
/// reaches the backend.
#[tokio::test]
async fn an_overdue_sandbox_is_not_found_to_extend_restore_and_fork() {
    use crate::runner::{ids::SandboxId, keys::tests::TENANT};
    use soma::{BackendKind, MachineName, SandboxEntry, SandboxLiveness, SandboxPhase};

    let engine = Arc::new(Engine::default());
    engine.checkpoint_enabled.store(true, Ordering::SeqCst);
    let runner = runner(&engine, r#""*""#, "null");
    let id = id_of(&call(&runner, http::Method::POST, "/api/v1/sandboxes", "{}").await);
    let source = SandboxId::parse(&id).expect("sandbox id");
    // The durable tenant label vouches for the source, as it would for one the runner lost.
    engine
        .listed
        .lock()
        .expect("listed")
        .push(SandboxEntry::new(
            source.instance_id().expect("instance"),
            SandboxPhase::Active,
            BackendKind::LinuxKvm,
            Some(MachineName::parse(format!("t-{TENANT}")).expect("label")),
            SandboxLiveness::Live,
        ));
    let path = format!("/api/v1/sandboxes/{id}");
    let post = |suffix: &str, body: String| {
        let (runner, path) = (&runner, format!("{path}{suffix}"));
        async move { call(runner, http::Method::POST, &path, &body).await }
    };
    let checkpoint = post("/checkpoints", String::new()).await;
    let checkpoint = body_of(&checkpoint)["checkpoint_id"]
        .as_str()
        .expect("id")
        .to_owned();
    let operation = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let fork = format!(r#"{{"checkpoint_id":"{checkpoint}","operation_id":"{operation}"}}"#);
    let forked = post("/fork", fork.clone()).await;
    assert_eq!(forked.status, 200);
    let copy = SandboxId::parse(body_of(&forked)["id"].as_str().expect("id")).expect("copy");

    let restore = serde_json::json!({
        "operation_id": "cccccccccccccccccccccccccccccccc",
        "checkpoint_id": checkpoint,
        "image": "node:22",
        "shape": soma::MachineShape::new(1, 1024, 256).expect("shape"),
    });

    for (sandbox, suffix, body) in [
        (&source, "/restore", restore.to_string()),
        (&copy, "/fork", fork.clone()),
    ] {
        let claimed = runner.sandboxes().begin_destroy(sandbox, TENANT);
        assert!(claimed.is_ok());
        let refused = post(suffix, body).await;
        assert_eq!(refused.status, 409, "{suffix}");
        assert_eq!(body_of(&refused)["error"]["code"], "SANDBOX_BUSY");
        runner.sandboxes().release(sandbox);
    }

    let soon = Some(Duration::from_millis(20));
    for sandbox in [&source, &copy] {
        assert!(runner.sandboxes().extend(sandbox, TENANT, soon).is_ok());
    }
    tokio::time::sleep(Duration::from_millis(60)).await;

    let not_found = |response: &RunnerResponse, what: &str| {
        assert_eq!(response.status, 404, "{what}");
        assert_eq!(body_of(response)["error"]["code"], "NOT_FOUND", "{what}");
    };
    let extended = call(&runner, http::Method::PATCH, &path, r#"{"timeout":600}"#).await;
    not_found(
        &extended,
        "an extend does not move a deadline that has passed",
    );
    let exec = post("/exec", r#"{"command":"true"}"#.to_owned()).await;
    not_found(&exec, "so the sandbox does not come back");
    not_found(
        &post("/restore", restore.to_string()).await,
        "a restore of it",
    );
    assert!(engine.restore_names.lock().expect("names").is_empty());
    not_found(&post("/fork", fork).await, "a fork onto the overdue copy");
    assert_eq!(engine.forks.load(Ordering::SeqCst), 1);

    // The checkpoint outlives its source, and is still forked and discarded.
    let elsewhere = format!(r#"{{"checkpoint_id":"{checkpoint}"}}"#);
    assert_eq!(post("/fork", elsewhere).await.status, 200);
    let discard = format!("{path}/checkpoints/{checkpoint}");
    let discarded = call(&runner, http::Method::DELETE, &discard, "").await;
    assert_eq!(discarded.status, 200);
}
