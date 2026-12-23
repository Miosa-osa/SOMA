//! Project scope on the runner: a key scoped to some projects reaches only their sandboxes.

use std::{
    sync::{Arc, atomic::Ordering},
    time::Instant,
};

use super::{
    Runner,
    flow_tests::{Engine, body_of, call, created_id, runner},
    scope_tests::labelled,
};
use crate::runner::{
    ids::SandboxId,
    keys::tests::{TENANT, event},
};

/// A key scoped to some projects reaches only the sandboxes of those projects, on every route
/// and not only on create.
#[tokio::test]
async fn a_scoped_key_reaches_only_the_sandboxes_of_its_projects() {
    let engine = Arc::new(Engine::default());
    let runner = runner(&engine, r#""*""#, "null");
    let created = call(
        &runner,
        http::Method::POST,
        "/api/v1/sandboxes",
        r#"{"project_id":"project-b"}"#,
    )
    .await;
    let id = created_id(&created);
    engine
        .listed
        .lock()
        .expect("listed")
        .push(labelled(&SandboxId::parse(&id).expect("id"), TENANT));
    // The same key, narrowed to another project by the feed.
    runner
        .keys()
        .apply(
            &event(&format!(
                r#"{{"seq":3,"kind":"key_upsert","key_hash":"{}","key_id":"k-1","tenant_id":"{TENANT}","user_id":null,"projects":["project-a"],"rate_per_s":null}}"#,
                crate::runner::keys::tests::hash_of(crate::runner::keys::tests::TOKEN)
            )),
            Instant::now(),
        )
        .expect("applies");

    let sandbox = format!("/api/v1/sandboxes/{id}");
    let exec = call(
        &runner,
        http::Method::POST,
        &format!("{sandbox}/exec"),
        r#"{"command":"true"}"#,
    )
    .await;
    assert_eq!(exec.status, 404, "another project's sandbox is not there");
    assert_eq!(engine.execs.load(Ordering::SeqCst), 0);
    let destroyed = call(&runner, http::Method::DELETE, &sandbox, "").await;
    assert_eq!(destroyed.status, 404);
    assert_eq!(engine.destroys.load(Ordering::SeqCst), 0);
    let listed = call(&runner, http::Method::GET, "/api/v1/sandboxes", "").await;
    let body: serde_json::Value = serde_json::from_slice(&listed.body).expect("JSON");
    assert_eq!(body["result"]["count"], 0, "nor is it listed");
}

/// Narrows or widens the test key's project scope, as the feed would.
fn rescope(runner: &Runner, seq: u64, projects: &str) {
    use crate::runner::keys::tests::{TOKEN, hash_of};
    runner
        .keys()
        .apply(
            &event(&format!(
                r#"{{"seq":{seq},"kind":"key_upsert","key_hash":"{}","key_id":"k-1","tenant_id":"{TENANT}","user_id":null,"projects":{projects},"rate_per_s":null}}"#,
                hash_of(TOKEN)
            )),
            Instant::now(),
        )
        .expect("applies");
}

/// The routes that reach a sandbox's durable state without holding its record - fork, restore
/// and the removal of a checkpoint - are inside the project scope too: the tenant label they
/// verify says nothing of projects.
#[tokio::test]
async fn a_scoped_key_cannot_fork_restore_or_uncheckpoint_another_projects_sandbox() {
    let engine = Arc::new(Engine::default());
    engine.checkpoint_enabled.store(true, Ordering::SeqCst);
    let runner = runner(&engine, r#""*""#, "null");
    let created = call(
        &runner,
        http::Method::POST,
        "/api/v1/sandboxes",
        r#"{"project_id":"project-b"}"#,
    )
    .await;
    let id = created_id(&created);
    engine
        .listed
        .lock()
        .expect("listed")
        .push(labelled(&SandboxId::parse(&id).expect("id"), TENANT));
    let sandbox = format!("/api/v1/sandboxes/{id}");
    let captured = call(
        &runner,
        http::Method::POST,
        &format!("{sandbox}/checkpoints"),
        "",
    )
    .await;
    assert_eq!(captured.status, 200);
    let checkpoint = body_of(&captured)["checkpoint_id"]
        .as_str()
        .expect("checkpoint_id")
        .to_owned();
    let fork = format!(r#"{{"checkpoint_id":"{checkpoint}"}}"#);
    let digest = format!(r#"{{"state_digest":"sha256:{}"}}"#, "22".repeat(32));
    let unindexed = format!("{sandbox}/checkpoints/{}", "c".repeat(32));

    rescope(&runner, 3, r#"["project-a"]"#);
    let forked = call(
        &runner,
        http::Method::POST,
        &format!("{sandbox}/fork"),
        &fork,
    )
    .await;
    assert_eq!(forked.status, 404, "another project's sandbox is no source");
    assert_eq!(engine.forks.load(Ordering::SeqCst), 0);
    let restore = serde_json::json!({
        "operation_id": "a".repeat(32),
        "checkpoint_id": checkpoint,
        "image": "node:22",
        "shape": soma::MachineShape::new(1, 1024, 256).unwrap(),
    })
    .to_string();
    let restored = call(
        &runner,
        http::Method::POST,
        &format!("{sandbox}/restore"),
        &restore,
    )
    .await;
    assert_eq!(restored.status, 404, "nor does a restore say it is there");
    assert!(engine.restore_names.lock().expect("names").is_empty());
    for (path, body) in [
        (format!("/api/v1/checkpoints/{checkpoint}"), ""),
        (format!("{sandbox}/checkpoints/{checkpoint}"), ""),
        // A checkpoint the index does not hold is resolved from the body instead.
        (unindexed, digest.as_str()),
    ] {
        let deleted = call(&runner, http::Method::DELETE, &path, body).await;
        assert_eq!(deleted.status, 404, "{path}");
    }
    assert_eq!(engine.checkpoints.lock().expect("checkpoints").len(), 1);

    // Its own project's key may fork it, and the fork stays in that project.
    rescope(&runner, 4, r#"["project-b"]"#);
    let forked = call(
        &runner,
        http::Method::POST,
        &format!("{sandbox}/fork"),
        &fork,
    )
    .await;
    assert_eq!(forked.status, 200);
    let copy = body_of(&forked)["id"].as_str().expect("id").to_owned();
    rescope(&runner, 5, r#"["project-a"]"#);
    let exec = call(
        &runner,
        http::Method::POST,
        &format!("/api/v1/sandboxes/{copy}/exec"),
        r#"{"command":"true"}"#,
    )
    .await;
    assert_eq!(exec.status, 404, "a fork is in its source's project");
    assert_eq!(engine.execs.load(Ordering::SeqCst), 0);
}
