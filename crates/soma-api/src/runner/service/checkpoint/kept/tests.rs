use std::{
    sync::{Arc, atomic::Ordering},
    time::Instant,
};

use crate::runner::{
    keys::tests::{TENANT, TOKEN, event, hash_of},
    service::{
        Runner,
        flow_tests::{Engine, body_of, call, created_id, runner},
    },
};

const LIST: &str = "/api/v1/checkpoints";
const SANDBOXES: &str = "/api/v1/sandboxes";

fn told(runner: &Runner, line: &str) {
    runner
        .keys()
        .apply(&event(line), Instant::now())
        .expect("applies");
}

fn plan(runner: &Runner, seq: u64, limits: &str) {
    told(
        runner,
        &format!(
            r#"{{"seq":{seq},"kind":"tenant_policy","tenant_id":"{TENANT}","soma":true,"suspended":false{limits}}}"#
        ),
    );
}

async fn sandbox(engine: &Arc<Engine>, runner: &Runner) -> String {
    engine.checkpoint_enabled.store(true, Ordering::SeqCst);
    let created = call(runner, http::Method::POST, SANDBOXES, "{}").await;
    created_id(&created)
}

#[tokio::test]
async fn a_checkpoint_past_the_plan_is_refused_with_the_limit_and_nothing_is_captured() {
    let engine = Arc::new(Engine::default());
    let runner = runner(&engine, r#""*""#, "null");
    let id = sandbox(&engine, &runner).await;
    let path = format!("{SANDBOXES}/{id}/checkpoints");
    let capture = async || call(&runner, http::Method::POST, &path, "").await;

    // A control plane that states no limits leaves captures as they were.
    assert_eq!(capture().await.status, 200);

    for (seq, limits, field, limit) in [
        (4, r#","max_checkpoints":1"#, "checkpoints", 1),
        (
            5,
            r#","max_checkpoint_bytes":5000"#,
            "checkpoint_bytes",
            5_000,
        ),
    ] {
        plan(&runner, seq, limits);
        let refused = capture().await;
        assert_eq!(refused.status, 403, "{field}");
        let error = &body_of(&refused)["error"];
        assert_eq!(error["code"], "PLAN_LIMIT_EXCEEDED");
        assert_eq!(error["retryable"], false);
        assert_eq!(error["details"]["field"], field);
        assert_eq!(error["details"]["limit"], limit);
        assert_eq!(engine.checkpoints.lock().expect("held").len(), 1);
    }

    plan(
        &runner,
        6,
        r#","max_checkpoints":2,"max_checkpoint_bytes":null"#,
    );
    assert_eq!(capture().await.status, 200);
}

#[tokio::test]
async fn a_tenant_lists_its_checkpoints_with_the_disk_space_each_takes() {
    let engine = Arc::new(Engine::default());
    let runner = runner(&engine, r#""*""#, "null");
    let id = sandbox(&engine, &runner).await;
    let path = format!("{SANDBOXES}/{id}/checkpoints");
    let captured = body_of(&call(&runner, http::Method::POST, &path, "").await);
    assert_eq!(captured["disk_bytes"], 4_096);

    let listed = call(&runner, http::Method::GET, LIST, "").await;
    assert_eq!(listed.status, 200);
    let listed = body_of(&listed);
    assert_eq!(listed["count"], 1);
    assert_eq!(listed["disk_bytes"], 4_096);
    let entry = &listed["checkpoints"][0];
    assert_eq!(entry["checkpoint_id"], captured["checkpoint_id"]);
    assert_eq!(entry["sandbox_id"], id.as_str());
    assert_eq!(entry["disk_bytes"], 4_096);
    assert_eq!(entry["requested"], true);
    assert_eq!(entry["result"], captured["result"]);

    // The sandbox names no project, so a key limited to one does not hear of its checkpoint.
    told(
        &runner,
        &format!(
            r#"{{"seq":9,"kind":"key_upsert","key_hash":"{}","key_id":"k-1","tenant_id":"{TENANT}","user_id":null,"projects":["11111111-1111-4111-8111-111111111111"],"rate_per_s":null}}"#,
            hash_of(TOKEN)
        ),
    );
    let scoped = call(&runner, http::Method::GET, LIST, "").await;
    assert_eq!(body_of(&scoped)["count"], 0);
}
