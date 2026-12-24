//! Forwarded terminal reads that wait for output, against the pool the runner leases from.

use std::{
    sync::{Arc, atomic::Ordering},
    time::{Duration, Instant},
};

use super::super::{
    flow_tests::{Engine, call, call_as, created_id, pooled_runner},
    second_tenant::{self, OTHER_TOKEN},
};
use crate::runner::keys::tests::TOKEN;

const WORKERS: usize = 4;
const READ_WAIT: Duration = Duration::from_millis(1_500);

/// One idle terminal per worker, each on its own sandbox and each waiting for output through the
/// runner. Before the runner counted its waiting reads they held every facade between them, and
/// any other request on the host was refused `503 runtime_busy` while the terminals stayed open.
///
/// The terminals belong to two tenants, half each, because one tenant alone may not have a call
/// in flight for every worker: its share of the pool would refuse the last of them first.
#[tokio::test(flavor = "multi_thread")]
async fn idle_terminals_read_through_the_runner_leave_facades_for_other_requests() {
    let engine = Arc::new(Engine::default());
    engine.terminal_silent.store(true, Ordering::SeqCst);
    let runner = pooled_runner(&engine, WORKERS);
    second_tenant::admit(&runner, 3);
    let runner = Arc::new(runner);
    let mut sandboxes = Vec::new();
    for index in 0..WORKERS {
        let token = if index % 2 == 0 { TOKEN } else { OTHER_TOKEN };
        let created = call_as(&runner, token, http::Method::POST, "/api/v1/sandboxes", "").await;
        assert_eq!(created.status, 201);
        sandboxes.push((token, created_id(&created)));
    }

    let body = format!(r#"{{"wait_ms":{}}}"#, READ_WAIT.as_millis());
    let started = Instant::now();
    let readers: Vec<_> = sandboxes
        .iter()
        .map(|(token, id)| {
            let (runner, body, token) = (Arc::clone(&runner), body.clone(), *token);
            let path = format!("/api/v1/sandboxes/{id}/terminal/read");
            tokio::spawn(
                async move { call_as(&runner, token, http::Method::POST, &path, &body).await },
            )
        })
        .collect();
    tokio::time::sleep(Duration::from_millis(300)).await;

    let exec = call(
        &runner,
        http::Method::POST,
        &format!("/api/v1/sandboxes/{}/exec", sandboxes[0].1),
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
