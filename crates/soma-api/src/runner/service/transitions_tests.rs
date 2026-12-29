//! The journal lines of a pause, a resume and a resize.

use std::sync::{Arc, atomic::Ordering};

use super::{
    Runner,
    flow_tests::{Engine, call, created_id, runner},
};
use crate::runner::journal::tests::{entry, wait_for};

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
