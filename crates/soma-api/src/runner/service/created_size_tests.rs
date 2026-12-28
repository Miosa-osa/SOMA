//! The size a sandbox is billed by, on the journal line that says it was created.

use std::sync::{Arc, atomic::Ordering};

use soma::MachineShape;

use crate::runner::{
    ids::SandboxId,
    journal::Size,
    keys::tests::TENANT,
    service::{
        flow_tests::{Engine, body_of, call, created_id, runner},
        scope_tests::labelled,
    },
};

const CHECKPOINT: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const FORK: &str = "cccccccccccccccccccccccccccccccc";

/// The line named no size, so every sandbox was charged as the smallest one there is.
#[tokio::test]
async fn a_create_journals_the_size_it_answered() {
    let runner = runner(&Arc::new(Engine::default()), r#""*""#, "null");
    let created = call(&runner, http::Method::POST, "/api/v1/sandboxes", "{}").await;
    assert_eq!(created.status, 201);

    let answer = body_of(&created);
    let line = created.journal.expect("a create is paperwork");
    let line = serde_json::to_value(line).expect("line");
    assert_eq!(line["cpu_count"], answer["cpu_count"]);
    assert_eq!(line["memory_mb"], answer["memory_mb"]);
    let disk = runner.config.launch.shape.storage_mib();
    assert_eq!(line["disk_mb"], disk);
}

/// A forked sandbox was on no `create` line, so it ran without ever being counted.
#[tokio::test]
async fn a_fork_journals_one_create_of_its_sandbox_with_its_sources_size() {
    let engine = Arc::new(Engine::default());
    engine.checkpoint_enabled.store(true, Ordering::SeqCst);
    let large = MachineShape::new(8, 16 * 1024, 20 * 1024).expect("shape");
    *engine.recorded_shape.lock().expect("shape") = Some(large.clone());
    let runner = runner(&engine, r#""*""#, "null");
    let created = call(&runner, http::Method::POST, "/api/v1/sandboxes", "{}").await;
    let source = SandboxId::parse(&created_id(&created)).expect("id");
    let listed = labelled(&source, TENANT);
    engine.listed.lock().expect("listed").push(listed);
    let path = format!("/api/v1/sandboxes/{source}");
    let body = format!(r#"{{"operation_id":"{CHECKPOINT}"}}"#);
    let capture = format!("{path}/checkpoints");
    assert_eq!(
        call(&runner, http::Method::POST, &capture, &body)
            .await
            .status,
        200
    );

    // The second is the same fork sent again, and names the sandbox the first one made.
    let body = format!(r#"{{"checkpoint_id":"{CHECKPOINT}","operation_id":"{FORK}"}}"#);
    let mut forked = Vec::new();
    for _ in 0..2 {
        let fork = format!("{path}/fork");
        let answered = call(&runner, http::Method::POST, &fork, &body).await;
        assert_eq!(answered.status, 200, "{:?}", body_of(&answered));
        forked.push(body_of(&answered)["id"].clone());
    }
    assert_eq!(forked[0], forked[1]);

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while runner.journal().written_offset() == 0 && std::time::Instant::now() < deadline {
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    let journal = std::fs::read_to_string(runner.journal().path()).expect("journal");
    let lines: Vec<serde_json::Value> = journal
        .lines()
        .map(|line| serde_json::from_str(line).expect("line"))
        .collect();
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert_eq!(lines[0]["kind"], "create");
    assert_eq!(lines[0]["status"], 201);
    assert_eq!(lines[0]["sandbox_id"], forked[0]);
    assert_eq!(lines[0]["tenant_id"], TENANT);
    let size: Size = serde_json::from_value(lines[0].clone()).expect("size");
    assert_eq!(size, Size::of(&large));
}
