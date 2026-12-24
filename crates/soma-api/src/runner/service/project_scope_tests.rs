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

const PROJECT_B_BODY: &str = r#"{"project_id":"22222222-2222-4222-8222-222222222222"}"#;
const ONLY_A: &str = r#"["11111111-1111-4111-8111-111111111111"]"#;
const ONLY_B: &str = r#"["22222222-2222-4222-8222-222222222222"]"#;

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
        PROJECT_B_BODY,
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
                r#"{{"seq":3,"kind":"key_upsert","key_hash":"{}","key_id":"k-1","tenant_id":"{TENANT}","user_id":null,"projects":["11111111-1111-4111-8111-111111111111"],"rate_per_s":null}}"#,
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
        PROJECT_B_BODY,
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

    rescope(&runner, 3, ONLY_A);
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
    rescope(&runner, 4, ONLY_B);
    let forked = call(
        &runner,
        http::Method::POST,
        &format!("{sandbox}/fork"),
        &fork,
    )
    .await;
    assert_eq!(forked.status, 200);
    let copy = body_of(&forked)["id"].as_str().expect("id").to_owned();
    rescope(&runner, 5, ONLY_A);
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

/// Publishes the test token under another key id, as a different key of the tenant would be.
fn rekey(runner: &Runner, seq: u64, key_id: &str, projects: &str) {
    use crate::runner::keys::tests::{TOKEN, hash_of};
    runner
        .keys()
        .apply(
            &event(&format!(
                r#"{{"seq":{seq},"kind":"key_upsert","key_hash":"{}","key_id":"{key_id}","tenant_id":"{TENANT}","user_id":null,"projects":{projects},"rate_per_s":null}}"#,
                hash_of(TOKEN)
            )),
            Instant::now(),
        )
        .expect("applies");
}

/// A sandbox made by an unscoped key that named no project is in no project, so a key pinned to
/// one scope entry does not reach it. What that pinned key creates without naming a project stays
/// inside the key's scope, and is journaled with no project: the entry of a pinned key is a
/// workspace on the platform, and the journal's `project_id` is read as a project.
#[tokio::test]
async fn a_scoped_key_reaches_no_projectless_sandbox_and_creates_inside_its_scope() {
    let engine = Arc::new(Engine::default());
    let runner = runner(&engine, r#""*""#, "null");
    let elsewhere = created_id(&call(&runner, http::Method::POST, "/api/v1/sandboxes", "").await);
    let sandbox = format!("/api/v1/sandboxes/{elsewhere}");

    rekey(&runner, 3, "k-2", ONLY_A);
    let exec = call(
        &runner,
        http::Method::POST,
        &format!("{sandbox}/exec"),
        r#"{"command":"true"}"#,
    )
    .await;
    assert_eq!(
        exec.status, 404,
        "a sandbox in no project is outside a pinned key"
    );
    assert_eq!(engine.execs.load(Ordering::SeqCst), 0);
    let destroyed = call(&runner, http::Method::DELETE, &sandbox, "").await;
    assert_eq!(destroyed.status, 404);
    assert_eq!(engine.destroys.load(Ordering::SeqCst), 0);

    let created = call(&runner, http::Method::POST, "/api/v1/sandboxes", "").await;
    assert_eq!(created.status, 201);
    let journaled = created.journal.as_ref().expect("journaled");
    assert_eq!(
        journaled.project_id, None,
        "the scope entry it was placed in is not a project the caller named"
    );
    let outside = call(
        &runner,
        http::Method::POST,
        "/api/v1/sandboxes",
        PROJECT_B_BODY,
    )
    .await;
    assert_eq!(outside.status, 403);

    // Placed in the key's entry all the same: another key of that entry reaches it, and a key
    // of another entry, its maker re-scoped included, does not.
    let placed = format!("/api/v1/sandboxes/{}/exec", created_id(&created));
    rekey(&runner, 4, "k-3", ONLY_A);
    let inside = call(
        &runner,
        http::Method::POST,
        &placed,
        r#"{"command":"true"}"#,
    )
    .await;
    assert_eq!(inside.status, 200);
    assert_eq!(inside.journal.expect("journaled").project_id, None);
    rekey(&runner, 5, "k-2", ONLY_B);
    let elsewhere = call(
        &runner,
        http::Method::POST,
        &placed,
        r#"{"command":"true"}"#,
    )
    .await;
    assert_eq!(elsewhere.status, 404);
}

/// A key scoped to no project at all can create nothing, and is told so as a permission answer:
/// no `project_id` it could send would be accepted, so asking it to name one would be a lie.
#[tokio::test]
async fn a_key_scoped_to_nothing_is_forbidden_to_create_rather_than_asked_for_a_project() {
    let engine = Arc::new(Engine::default());
    let runner = runner(&engine, "[]", "null");

    let created = call(&runner, http::Method::POST, "/api/v1/sandboxes", "").await;

    assert_eq!(created.status, 403);
    assert_eq!(body_of(&created)["error"], "forbidden");
    assert_eq!(engine.launches.load(Ordering::SeqCst), 0);
}

/// A key with several projects that names none is the caller that can fix its own request.
#[tokio::test]
async fn a_key_with_several_projects_is_asked_to_name_one() {
    let engine = Arc::new(Engine::default());
    let both = r#"["11111111-1111-4111-8111-111111111111","22222222-2222-4222-8222-222222222222"]"#;
    let runner = runner(&engine, both, "null");

    let created = call(&runner, http::Method::POST, "/api/v1/sandboxes", "").await;

    assert_eq!(created.status, 400);
    assert_eq!(body_of(&created)["error"]["details"]["field"], "project_id");
}
