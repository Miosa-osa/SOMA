use std::{
    sync::{Arc, atomic::Ordering},
    time::Instant,
};

use soma::MachineShape;

use crate::runner::{
    ids::SandboxId,
    keys::tests::{TENANT, event},
    service::{
        Runner,
        flow_tests::{Engine, body_of, call, created_id, runner},
        scope_tests::labelled,
    },
};

const SANDBOXES: &str = "/api/v1/sandboxes";
const CHECKPOINT: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

/// Has the feed state the tenant's policy again, now with `limits`.
fn state(runner: &Runner, seq: u64, limits: &str) {
    let line = format!(
        r#"{{"seq":{seq},"kind":"tenant_policy","tenant_id":"{TENANT}","soma":true,"suspended":false{limits}}}"#
    );
    runner
        .keys()
        .apply(&event(&line), Instant::now())
        .expect("applies");
}

#[tokio::test]
async fn a_create_larger_than_the_plan_is_refused_and_one_at_its_limit_is_not() {
    let engine = Arc::new(Engine::default());
    let runner = runner(&engine, r#""*""#, "null");
    // This runner makes one size only, of one CPU and 512 MB.
    let create = async || call(&runner, http::Method::POST, SANDBOXES, "{}").await;

    // A control plane that states no limits leaves creates as they were.
    assert_eq!(create().await.status, 201);

    state(&runner, 4, r#","max_cpu_count":1,"max_memory_mb":511"#);
    let refused = create().await;
    assert_eq!(refused.status, 403);
    let error = &body_of(&refused)["error"];
    assert_eq!(error["code"], "PLAN_LIMIT_EXCEEDED");
    assert_eq!(error["details"]["field"], "memory_mb");
    assert_eq!(error["details"]["limit"], 511);
    assert_eq!(engine.launches.load(Ordering::SeqCst), 1);
    assert_eq!(runner.sandboxes().live(), 1);

    state(&runner, 5, r#","max_cpu_count":1,"max_memory_mb":512.0"#);
    assert_eq!(create().await.status, 201);
}

#[tokio::test]
async fn a_running_sandbox_cannot_be_grown_past_the_plan() {
    let engine = Arc::new(Engine::default());
    let runner = runner(&engine, r#""*""#, "null");
    state(&runner, 4, r#","max_cpu_count":2,"max_memory_mb":2048"#);
    let created = call(&runner, http::Method::POST, SANDBOXES, "{}").await;
    let path = format!("{SANDBOXES}/{}/resources", created_id(&created));
    let resize = async |body: &str| call(&runner, http::Method::PATCH, &path, body).await;

    for body in [r#"{"memory_mb":4096}"#, r#"{"cpu_count":3}"#] {
        let refused = resize(body).await;
        assert_eq!(refused.status, 403, "{body}");
        assert_eq!(body_of(&refused)["error"]["code"], "PLAN_LIMIT_EXCEEDED");
    }
    // Within the plan the host decides, and this one cannot resize.
    let host = resize(r#"{"cpu_count":2,"memory_mb":2048}"#).await;
    assert_ne!(host.status, 403, "{:?}", body_of(&host));
}

/// A checkpoint of a large sandbox outlives the plan that allowed it.
#[tokio::test]
async fn a_fork_larger_than_the_plan_is_refused() {
    let engine = Arc::new(Engine::default());
    engine.checkpoint_enabled.store(true, Ordering::SeqCst);
    let large = MachineShape::new(8, 16 * 1024, 20 * 1024).expect("shape");
    *engine.recorded_shape.lock().expect("shape") = Some(large);
    let runner = runner(&engine, r#""*""#, "null");
    let created = call(&runner, http::Method::POST, SANDBOXES, "{}").await;
    let source = SandboxId::parse(&created_id(&created)).expect("id");
    let listed = labelled(&source, TENANT);
    engine.listed.lock().expect("listed").push(listed);
    let path = format!("{SANDBOXES}/{source}");
    let body = format!(r#"{{"operation_id":"{CHECKPOINT}"}}"#);
    let capture = format!("{path}/checkpoints");
    let captured = call(&runner, http::Method::POST, &capture, &body).await;
    assert_eq!(captured.status, 200);

    let fork = async |operation: &str| {
        let body = format!(r#"{{"checkpoint_id":"{CHECKPOINT}","operation_id":"{operation}"}}"#);
        call(&runner, http::Method::POST, &format!("{path}/fork"), &body).await
    };
    let before = "cccccccccccccccccccccccccccccccc";
    assert_eq!(fork(before).await.status, 200);

    state(&runner, 4, r#","max_memory_mb":2048"#);
    let refused = fork("dddddddddddddddddddddddddddddddd").await;
    assert_eq!(refused.status, 403, "{:?}", body_of(&refused));
    assert_eq!(engine.forks.load(Ordering::SeqCst), 1);
    assert_eq!(
        runner.sandboxes().live(),
        2,
        "the refused fork holds no place"
    );
    // The one made before is still answered for when its fork is sent again.
    assert_eq!(fork(before).await.status, 200);
}
