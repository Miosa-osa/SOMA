//! A sandbox a destroy has claimed, and a destroy that gave up waiting for its turn at one.

use std::{
    sync::{Arc, atomic::Ordering, mpsc},
    time::{Duration, Instant},
};

use super::{
    super::flow_tests::{Engine, body_of, call, reap_until_destroyed, runner},
    id_of,
};
use crate::runner::{ids::SandboxId, keys::tests::TENANT, service::scope_tests::labelled};

/// The facade gives up after a bounded wait with the store's conflict. That is a sandbox in use,
/// not a destroy whose outcome is unknown: it is answered as the busy sandbox it is, stays
/// recorded, and the same destroy sent again ends it.
#[tokio::test]
async fn a_destroy_that_gave_up_waiting_is_answered_busy_and_finished_by_its_repeat() {
    let engine = Arc::new(Engine::default());
    engine.destroys_held.store(1, Ordering::SeqCst);
    let runner = runner(&engine, r#""*""#, "null");
    let id = id_of(&call(&runner, http::Method::POST, "/api/v1/sandboxes", "{}").await);
    let path = format!("/api/v1/sandboxes/{id}");

    let held = call(&runner, http::Method::DELETE, &path, "").await;
    assert_eq!(held.status, 409);
    let error = &body_of(&held)["error"];
    assert_eq!(error["code"], "SANDBOX_BUSY");
    assert_eq!(error["retryable"], true);
    assert_eq!(held.journal.expect("a destroy is paperwork").status, 409);
    assert_eq!(runner.sandboxes().live(), 1, "it still holds its machine");

    let repeated = call(&runner, http::Method::DELETE, &path, "").await;
    assert_eq!(repeated.status, 200);
    assert_eq!(engine.destroys.load(Ordering::SeqCst), 1);
    assert_eq!(runner.sandboxes().live(), 0);
}

/// The reaper's destroy gives up the same way, and the next sweep tries again.
#[tokio::test]
async fn an_expired_sandbox_whose_destroy_gave_up_is_ended_by_a_later_sweep() {
    let engine = Arc::new(Engine::default());
    engine.destroys_held.store(1, Ordering::SeqCst);
    let runner = runner(&engine, r#""*""#, "null");
    let body = r#"{"timeout_sec":1}"#;
    let created = call(&runner, http::Method::POST, "/api/v1/sandboxes", body).await;
    assert_eq!(created.status, 201);

    reap_until_destroyed(&runner, &engine).await;

    assert_eq!(engine.destroys_held.load(Ordering::SeqCst), 0);
    assert_eq!(runner.sandboxes().live(), 0);
}

/// The reaper claims a batch and destroys it one sandbox after another, and a caller's destroy can
/// wait for its turn. A call answered as served in between would be about a sandbox that is gone
/// a moment later, so each is refused until the destroy has ended or given the sandbox back.
#[tokio::test]
async fn nothing_starts_on_or_extends_a_sandbox_a_destroy_has_claimed() {
    let engine = Arc::new(Engine::default());
    let runner = runner(&engine, r#""*""#, "null");
    let id = id_of(&call(&runner, http::Method::POST, "/api/v1/sandboxes", "{}").await);
    let sandbox = SandboxId::parse(&id).expect("id");
    let path = format!("/api/v1/sandboxes/{id}");
    let write = format!("{path}/fs/write");
    let sandboxes = runner.sandboxes();
    let day = Duration::from_hours(24);
    let calls = [
        (http::Method::PATCH, &path, r#"{"timeout":600}"#),
        (
            http::Method::POST,
            &write,
            r#"{"path":"/tmp/a","content":"a"}"#,
        ),
        (http::Method::DELETE, &path, ""),
    ];

    for by_the_reaper in [true, false] {
        if by_the_reaper {
            let claimed = sandboxes.claim_expired(Instant::now() + day, |_| None);
            assert_eq!(claimed.len(), 1);
        } else {
            sandboxes.begin_destroy(&sandbox, TENANT).expect("claimed");
        }
        for (method, path, body) in &calls {
            let refused = call(&runner, method.clone(), path, body).await;
            assert_eq!(refused.status, 409, "{method} {path}");
            let error = &body_of(&refused)["error"];
            assert_eq!(error["code"], "SANDBOX_BUSY");
            assert_eq!(error["retryable"], true);
        }
        assert_eq!(engine.destroys.load(Ordering::SeqCst), 0);
        // The destroy failed, so the sandbox serves again.
        sandboxes.release(&sandbox);
        let (method, path, body) = &calls[0];
        assert_eq!(call(&runner, method.clone(), path, body).await.status, 200);
    }
}

/// A destroy that ended while a restore waited for the machine's turn has closed the record, so
/// nothing would end, list or account for the machine that restore then built.
#[tokio::test]
async fn a_restore_whose_sandbox_was_destroyed_meanwhile_leaves_no_machine() {
    let engine = Arc::new(Engine::default());
    engine.checkpoint_enabled.store(true, Ordering::SeqCst);
    let runner = runner(&engine, r#""*""#, "null");
    let id = id_of(&call(&runner, http::Method::POST, "/api/v1/sandboxes", "{}").await);
    let path = format!("/api/v1/sandboxes/{id}");
    let restore_path = format!("{path}/restore");
    let body = serde_json::json!({
        "operation_id": "cccccccccccccccccccccccccccccccc",
        "checkpoint_id": "dddddddddddddddddddddddddddddddd",
        "image": "node:22",
        "shape": soma::MachineShape::new(1, 1024, 256).expect("shape"),
    })
    .to_string();
    let (release, gate) = mpsc::channel();
    *engine.launch_gate.lock().expect("gate") = Some(gate);

    let restore = call(&runner, http::Method::POST, &restore_path, &body);
    let destroy = async {
        while engine.launch_gate.lock().expect("gate").is_some() {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        let ended = call(&runner, http::Method::DELETE, &path, "").await;
        release.send(()).expect("the restore is still held");
        ended
    };
    let (restored, ended) = tokio::join!(restore, destroy);

    assert_eq!(ended.status, 200);
    assert_eq!(restored.status, 404);
    assert_eq!(
        engine.destroys.load(Ordering::SeqCst),
        2,
        "the second is the restored machine's"
    );
    assert_eq!(runner.sandboxes().live(), 0);
}

/// The same for a fork sent again, whose child its caller destroyed in between.
#[tokio::test]
async fn a_repeated_fork_whose_child_was_destroyed_meanwhile_leaves_no_machine() {
    let engine = Arc::new(Engine::default());
    engine.checkpoint_enabled.store(true, Ordering::SeqCst);
    let runner = runner(&engine, r#""*""#, "null");
    let source = id_of(&call(&runner, http::Method::POST, "/api/v1/sandboxes", "{}").await);
    let source = SandboxId::parse(&source).expect("id");
    let listed = labelled(&source, TENANT);
    engine.listed.lock().expect("listed").push(listed);
    let path = format!("/api/v1/sandboxes/{source}");
    let captured = call(
        &runner,
        http::Method::POST,
        &format!("{path}/checkpoints"),
        r#"{"operation_id":"dddddddddddddddddddddddddddddddd"}"#,
    )
    .await;
    assert_eq!(captured.status, 200);
    let fork = format!("{path}/fork");
    let body = r#"{"checkpoint_id":"dddddddddddddddddddddddddddddddd","operation_id":"cccccccccccccccccccccccccccccccc"}"#;
    let first = call(&runner, http::Method::POST, &fork, body).await;
    assert_eq!(first.status, 200);
    let child = body_of(&first)["id"].as_str().expect("id").to_owned();
    let (release, gate) = mpsc::channel();
    *engine.launch_gate.lock().expect("gate") = Some(gate);

    let repeated = call(&runner, http::Method::POST, &fork, body);
    let destroy = async {
        while engine.launch_gate.lock().expect("gate").is_some() {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        let path = format!("/api/v1/sandboxes/{child}");
        let ended = call(&runner, http::Method::DELETE, &path, "").await;
        release.send(()).expect("the fork is still held");
        ended
    };
    let (repeated, ended) = tokio::join!(repeated, destroy);

    assert_eq!(ended.status, 200);
    assert_eq!(repeated.status, 404);
    assert_eq!(engine.destroys.load(Ordering::SeqCst), 2);
    assert_eq!(runner.sandboxes().live(), 1, "the source");
}
