//! Forwarded terminal reads that wait for output, against the pool the runner leases from.

use std::{
    sync::{Arc, atomic::Ordering},
    time::{Duration, Instant},
};

use super::super::flow_tests::{Engine, call, created_id, pooled_runner};

const WORKERS: usize = 4;
const READ_WAIT: Duration = Duration::from_millis(1_500);

/// One idle terminal per worker, each on its own sandbox and each waiting for output through the
/// runner. Before the runner counted its waiting reads they held every facade between them, and
/// any other request on the host was refused `503 runtime_busy` while the terminals stayed open.
#[tokio::test(flavor = "multi_thread")]
async fn idle_terminals_read_through_the_runner_leave_facades_for_other_requests() {
    let engine = Arc::new(Engine::default());
    engine.terminal_silent.store(true, Ordering::SeqCst);
    let runner = Arc::new(pooled_runner(&engine, WORKERS));
    let mut sandboxes = Vec::new();
    for _ in 0..WORKERS {
        let created = call(&runner, http::Method::POST, "/api/v1/sandboxes", "").await;
        assert_eq!(created.status, 201);
        sandboxes.push(created_id(&created));
    }

    let body = format!(r#"{{"wait_ms":{}}}"#, READ_WAIT.as_millis());
    let started = Instant::now();
    let readers: Vec<_> = sandboxes
        .iter()
        .map(|id| {
            let (runner, body) = (Arc::clone(&runner), body.clone());
            let path = format!("/api/v1/sandboxes/{id}/terminal/read");
            tokio::spawn(async move { call(&runner, http::Method::POST, &path, &body).await })
        })
        .collect();
    tokio::time::sleep(Duration::from_millis(300)).await;

    let exec = call(
        &runner,
        http::Method::POST,
        &format!("/api/v1/sandboxes/{}/exec", sandboxes[0]),
        r#"{"command":"true"}"#,
    )
    .await;
    assert_eq!(exec.status, 200, "a command is served beside the reads");

    // Every read is still answered as a read that waited and saw nothing.
    for reader in readers {
        let answered = reader.await.expect("a read completes");
        assert_eq!(answered.status, 200);
        let envelope: serde_json::Value = serde_json::from_slice(&answered.body).expect("JSON");
        assert_eq!(envelope["result"]["output"]["byte_length"], 0);
        assert_eq!(envelope["result"]["ended"], false);
    }
    assert!(started.elapsed() >= READ_WAIT, "a read did not wait");
}
