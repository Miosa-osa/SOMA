//! The journal lines of a pause, a resume and a resize.

use std::sync::{Arc, atomic::Ordering, mpsc};

use super::{
    Runner,
    flow_tests::{Engine, call, created_id, recovered::list_on_host, runner},
};
use crate::runner::{
    ids::SandboxId,
    journal::tests::{entry, wait_for},
};

/// Pauses, resumes, resizes and pauses one sandbox, and gives its id.
async fn driven(runner: &Runner) -> String {
    let id = created_id(&call(runner, http::Method::POST, "/api/v1/sandboxes", "{}").await);
    for (method, suffix, body) in [
        (http::Method::POST, "pause", ""),
        (http::Method::POST, "resume", ""),
        (http::Method::PATCH, "resources", r#"{"memory_mb":4096}"#),
        (http::Method::POST, "pause", ""),
    ] {
        let path = format!("/api/v1/sandboxes/{id}/{suffix}");
        assert_eq!(call(runner, method, &path, body).await.status, 200);
    }
    id
}

fn engine() -> Arc<Engine> {
    let engine = Arc::new(Engine::default());
    engine.pause_enabled.store(true, Ordering::SeqCst);
    let shape = soma::MachineShape::new(2, 2_048, 10_240).expect("shape");
    *engine.recorded_shape.lock().expect("shape") = Some(shape);
    engine
}

fn lines(runner: &Runner, count: u64) -> Vec<serde_json::Value> {
    wait_for(runner.journal(), count);
    let text = std::fs::read_to_string(runner.journal().path()).expect("journal");
    let lines = text.lines().map(serde_json::from_str);
    lines.collect::<Result<_, _>>().expect("JSON")
}

#[tokio::test]
async fn a_pause_a_resume_and_a_resize_each_leave_a_line_with_what_the_sandbox_then_has() {
    let engine = engine();
    let runner = runner(&engine, r#""*""#, "null");
    runner.keys().follows_protocol(Some(3));

    let id = driven(&runner).await;

    let lines = lines(&runner, 4);
    let read: Vec<_> = lines
        .iter()
        .map(|line| {
            assert_eq!(line["sandbox_id"], id.as_str());
            assert_eq!(line["key_id"], "k-1");
            assert_eq!(
                (&line["cpu_count"], &line["disk_mb"]),
                (&2.into(), &10_240.into())
            );
            (
                line["kind"].as_str().expect("kind"),
                line["memory_mb"].as_u64().expect("memory"),
                line["held_disk_bytes"].as_u64(),
            )
        })
        .collect();
    assert_eq!(
        read,
        [
            ("pause", 2_048, Some(65_536)),
            ("resume", 2_048, None),
            ("resize", 4_096, None),
            ("pause", 4_096, Some(65_536)),
        ]
    );
}

/// A control plane that does not know a line refuses the batch it is in, and every line behind it.
#[tokio::test]
async fn a_control_plane_that_does_not_know_these_lines_is_sent_none() {
    let engine = engine();
    let runner = runner(&engine, r#""*""#, "null");
    runner.keys().follows_protocol(Some(2));

    driven(&runner).await;

    runner.journal().record(entry(201));
    let lines = lines(&runner, 1);
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["kind"], "create");
}

/// A host of an earlier release gives up on a paused machine that is asked its size, so a pause
/// asks before it and a repeated one does not ask.
#[tokio::test]
async fn a_repeated_pause_leaves_the_sandbox_able_to_resume() {
    let engine = engine();
    let runner = runner(&engine, r#""*""#, "null");
    runner.keys().follows_protocol(Some(3));
    let id = driven(&runner).await;

    for change in ["pause", "resume"] {
        let path = format!("/api/v1/sandboxes/{id}/{change}");
        assert_eq!(
            call(&runner, http::Method::POST, &path, "").await.status,
            200
        );
    }

    let lines = lines(&runner, 6);
    assert_eq!(lines[4]["kind"], "pause");
    assert!(lines[4].get("memory_mb").is_none());
    assert_eq!(lines[5]["memory_mb"], 4_096);
}

/// The host answers a restore it is sent again with what the first one did, and starts nothing.
#[tokio::test]
async fn a_restore_sent_again_does_not_say_that_a_paused_sandbox_runs() {
    let engine = engine();
    let runner = runner(&engine, r#""*""#, "null");
    runner.keys().follows_protocol(Some(3));
    let id = created_id(&call(&runner, http::Method::POST, "/api/v1/sandboxes", "{}").await);
    let restore = serde_json::json!({
        "operation_id": "1".repeat(32),
        "checkpoint_id": "2".repeat(32),
        "image": "python:3.12",
    })
    .to_string();

    for (change, body) in [
        ("restore", restore.as_str()),
        ("pause", ""),
        ("restore", restore.as_str()),
        ("resume", ""),
    ] {
        let path = format!("/api/v1/sandboxes/{id}/{change}");
        let answer = call(&runner, http::Method::POST, &path, body).await;
        assert_eq!(answer.status, 200, "{change}");
    }

    let kinds: Vec<_> = lines(&runner, 3)
        .iter()
        .map(|line| line["kind"].clone())
        .collect();
    assert_eq!(kinds, ["resume", "pause", "resume"]);
}

/// The nodes of a control plane state the protocol one by one, and a feed moves between them. The
/// reader of a pause whose resume is missing charges a running sandbox as a paused one.
#[tokio::test]
async fn the_lines_of_a_paused_sandbox_go_on_when_the_next_node_states_no_protocol() {
    let engine = engine();
    let first = runner(&engine, r#""*""#, "null");
    first.keys().follows_protocol(Some(3));
    let id = created_id(&call(&first, http::Method::POST, "/api/v1/sandboxes", "{}").await);
    let path = |change: &str| format!("/api/v1/sandboxes/{id}/{change}");
    let paused = call(&first, http::Method::POST, &path("pause"), "").await;
    assert_eq!(paused.status, 200);
    assert_eq!(lines(&first, 1)[0]["kind"], "pause");

    first.keys().follows_protocol(None);
    let resumed = call(&first, http::Method::POST, &path("resume"), "").await;
    assert_eq!(resumed.status, 200);
    // One the reader knows only from its create has no line to go on from.
    driven(&first).await;
    let paused = call(&first, http::Method::POST, &path("pause"), "").await;
    assert_eq!(paused.status, 200);
    let kinds: Vec<_> = lines(&first, 3)
        .iter()
        .map(|line| (line["sandbox_id"].clone(), line["kind"].clone()))
        .collect();
    let of = |kind: &str| (id.as_str().into(), kind.into());
    assert_eq!(kinds, [of("pause"), of("resume"), of("pause")]);

    // The next start has the ledger of this one, and its feed the same node.
    let sandbox = SandboxId::parse(&id).expect("id");
    list_on_host(&engine, &sandbox);
    let next = runner(&engine, r#""*""#, "null");
    let entry = |runner: &Runner| {
        let directory = runner.journal().directory().join("lifetimes");
        directory.join(format!("{id}.json"))
    };
    std::fs::copy(entry(&first), entry(&next)).expect("the ledger's entry");
    assert!(next.recover_sandboxes().await);
    let resumed = call(&next, http::Method::POST, &path("resume"), "").await;
    assert_eq!(resumed.status, 200);
    let lines = lines(&next, 1);
    assert_eq!(lines[0]["kind"], "resume");
    assert_eq!(lines[0]["sandbox_id"], id.as_str());
}

#[tokio::test]
async fn a_memory_that_cannot_be_read_is_not_stated_as_the_one_it_booted_with() {
    let engine = engine();
    engine.memory_unreadable.store(true, Ordering::SeqCst);
    let runner = runner(&engine, r#""*""#, "null");
    runner.keys().follows_protocol(Some(3));

    driven(&runner).await;

    for line in lines(&runner, 4) {
        assert!(line.get("memory_mb").is_none(), "{line}");
    }
}

/// A reader that counts paused time from each pause line would count it for ever.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_pause_line_follows_the_destroy_of_its_sandbox() {
    let engine = engine();
    let runner = Arc::new(runner(&engine, r#""*""#, "null"));
    runner.keys().follows_protocol(Some(3));
    let id = created_id(&call(&runner, http::Method::POST, "/api/v1/sandboxes", "{}").await);
    let (began, reading) = mpsc::channel();
    let (go_on, held) = mpsc::channel();
    *engine.held_disk_gate.lock().expect("gate") = Some((began, held));

    let path = format!("/api/v1/sandboxes/{id}");
    let pausing = tokio::spawn({
        let (runner, path) = (Arc::clone(&runner), format!("{path}/pause"));
        async move { call(&runner, http::Method::POST, &path, "").await.status }
    });
    tokio::task::spawn_blocking(move || reading.recv().expect("the pause reads the disk"))
        .await
        .expect("joined");
    let destroyed = call(&runner, http::Method::DELETE, &path, "").await;
    assert_eq!(destroyed.status, 200);
    go_on.send(()).expect("the pause waits");
    assert_eq!(pausing.await.expect("joined"), 200);

    runner.journal().record(entry(201));
    let lines = lines(&runner, 1);
    assert!(
        lines.iter().all(|line| line["kind"] != "pause"),
        "{lines:?}"
    );
}
