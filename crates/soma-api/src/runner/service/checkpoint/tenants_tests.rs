//! Checkpoints two callers gave the same id, through the runner's checkpoint routes.

use std::sync::{Arc, atomic::Ordering};

use crate::runner::{
    ids::SandboxId,
    keys::tests::TOKEN,
    service::{
        Runner, RunnerResponse,
        flow_tests::{Engine, body_of, call_as, created_id, runner},
        second_tenant::{self, OTHER_TOKEN},
    },
};

/// The id both callers choose: an `operation_id` is the caller's own, so nothing stops them.
fn backup() -> String {
    "b".repeat(32)
}

/// Creates a sandbox under `token` and captures a checkpoint of it named [`backup`].
async fn captured(runner: &Runner, token: &str) -> String {
    let created = call_as(runner, token, http::Method::POST, "/api/v1/sandboxes", "").await;
    assert_eq!(created.status, 201);
    let sandbox = created_id(&created);
    let capture = call_as(
        runner,
        token,
        http::Method::POST,
        &format!("/api/v1/sandboxes/{sandbox}/checkpoints"),
        &format!(r#"{{"operation_id":"{}"}}"#, backup()),
    )
    .await;
    assert_eq!(capture.status, 200);
    sandbox
}

fn instance_of(sandbox: &str) -> String {
    let id = SandboxId::parse(sandbox).expect("a sandbox id");
    id.instance_id().expect("an instance").as_str().to_owned()
}

async fn delete(runner: &Runner, token: &str, path: &str) -> RunnerResponse {
    call_as(runner, token, http::Method::DELETE, path, "").await
}

/// Two tenants each capture a checkpoint named alike. Indexed by that name alone, the second
/// capture replaced the first tenant's entry, and the first tenant's delete was answered `404`
/// from the second tenant's entry before its own checkpoint was ever looked for.
#[tokio::test]
async fn tenants_that_name_a_checkpoint_alike_each_keep_their_own() {
    let engine = Arc::new(Engine::default());
    engine.checkpoint_enabled.store(true, Ordering::SeqCst);
    let runner = runner(&engine, r#""*""#, "null");
    second_tenant::admit(&runner, 3);
    let mine = captured(&runner, TOKEN).await;
    let theirs = captured(&runner, OTHER_TOKEN).await;
    let by_name = format!("/api/v1/checkpoints/{}", backup());

    let deleted = delete(&runner, TOKEN, &by_name).await;
    assert_eq!(
        deleted.status,
        200,
        "{}",
        String::from_utf8_lossy(&deleted.body)
    );
    assert_eq!(
        body_of(&deleted)["result"]["instance_id"],
        instance_of(&mine),
        "the first tenant removed its own checkpoint"
    );
    let left: Vec<String> = engine
        .checkpoints
        .lock()
        .expect("checkpoints")
        .keys()
        .cloned()
        .collect();
    assert_eq!(left, [format!("{}/{}", instance_of(&theirs), backup())]);

    // Its entry is gone, and the other tenant's is not its to find.
    assert_eq!(delete(&runner, TOKEN, &by_name).await.status, 404);
    assert_eq!(delete(&runner, OTHER_TOKEN, &by_name).await.status, 200);
    assert!(engine.checkpoints.lock().expect("checkpoints").is_empty());
}

/// One tenant gives two of its sandboxes' checkpoints the same id. The id alone then names
/// neither, and the route that names the sandbox removes exactly that one.
#[tokio::test]
async fn a_name_one_tenant_used_twice_needs_its_sandbox() {
    let engine = Arc::new(Engine::default());
    engine.checkpoint_enabled.store(true, Ordering::SeqCst);
    let runner = runner(&engine, r#""*""#, "null");
    let first = captured(&runner, TOKEN).await;
    let second = captured(&runner, TOKEN).await;

    let by_name = format!("/api/v1/checkpoints/{}", backup());
    assert_eq!(delete(&runner, TOKEN, &by_name).await.status, 404);
    assert_eq!(engine.checkpoints.lock().expect("checkpoints").len(), 2);

    let of_first = format!("/api/v1/sandboxes/{first}/checkpoints/{}", backup());
    assert_eq!(delete(&runner, TOKEN, &of_first).await.status, 200);
    let left: Vec<String> = engine
        .checkpoints
        .lock()
        .expect("checkpoints")
        .keys()
        .cloned()
        .collect();
    assert_eq!(left, [format!("{}/{}", instance_of(&second), backup())]);
    // With one left, the name is enough again.
    assert_eq!(delete(&runner, TOKEN, &by_name).await.status, 200);
}
