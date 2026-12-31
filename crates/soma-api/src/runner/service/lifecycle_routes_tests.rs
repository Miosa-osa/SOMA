//! Tests for first-class runner pause/resume, checkpoint/fork/delete, and raw binary FS upload.

use std::{
    sync::{Arc, atomic::Ordering},
    time::Instant,
};

use bytes::Bytes;
use soma::{BackendKind, MachineName, SandboxEntry, SandboxLiveness, SandboxPhase};

use crate::runner::{
    body::{BodyFault, StreamedBody},
    ids::SandboxId,
    keys::tests::{TENANT, TOKEN},
};

use super::{
    Intake, RunnerRequest,
    flow_tests::{Engine, body_of, call, created_id, runner},
};

#[tokio::test]
async fn pause_resume_and_get_state_round_trip_on_runner() {
    let engine = Arc::new(Engine::default());
    engine.pause_enabled.store(true, Ordering::SeqCst);
    let runner = runner(&engine, r#""*""#, "null");

    let created = call(&runner, http::Method::POST, "/api/v1/sandboxes", "{}").await;
    assert_eq!(created.status, 201);
    let id = created_id(&created);

    let initial = call(
        &runner,
        http::Method::GET,
        &format!("/api/v1/sandboxes/{id}"),
        "",
    )
    .await;
    assert_eq!(initial.status, 200);
    let initial_body = body_of(&initial);
    assert_eq!(initial_body["state"], "running");
    assert_eq!(initial_body["result"]["state"], "ready");

    let paused = call(
        &runner,
        http::Method::POST,
        &format!("/api/v1/sandboxes/{id}/pause"),
        "{}",
    )
    .await;
    assert_eq!(paused.status, 200);
    let paused_body = body_of(&paused);
    assert_eq!(paused_body["state"], "paused");
    assert_eq!(paused_body["result"]["state"], "paused");

    let inspected_paused = call(
        &runner,
        http::Method::GET,
        &format!("/api/v1/sandboxes/{id}"),
        "",
    )
    .await;
    assert_eq!(inspected_paused.status, 200);
    assert_eq!(body_of(&inspected_paused)["state"], "paused");
    assert_eq!(body_of(&inspected_paused)["result"]["state"], "paused");

    let resumed = call(
        &runner,
        http::Method::POST,
        &format!("/api/v1/sandboxes/{id}/resume"),
        "",
    )
    .await;
    assert_eq!(resumed.status, 200);
    let resumed_body = body_of(&resumed);
    assert_eq!(resumed_body["state"], "running");
    assert_eq!(resumed_body["result"]["state"], "running");

    let inspected_running = call(
        &runner,
        http::Method::GET,
        &format!("/api/v1/sandboxes/{id}"),
        "",
    )
    .await;
    assert_eq!(inspected_running.status, 200);
    let inspected_running_body = body_of(&inspected_running);
    assert_eq!(inspected_running_body["state"], "running");
    assert_eq!(inspected_running_body["result"]["state"], "ready");
}

#[tokio::test]
async fn checkpoint_fork_and_delete_checkpoint_flow_works_on_runner() {
    let engine = Arc::new(Engine::default());
    engine.checkpoint_enabled.store(true, Ordering::SeqCst);
    let runner = runner(&engine, r#""*""#, "null");

    let created = call(&runner, http::Method::POST, "/api/v1/sandboxes", "{}").await;
    assert_eq!(created.status, 201);
    let id = created_id(&created);
    let parsed_id = SandboxId::parse(&id).expect("sandbox id");
    // Register durable owner record in the fake listing so `restore_owner` verifies the tenant.
    engine
        .listed
        .lock()
        .expect("listed")
        .push(SandboxEntry::new(
            parsed_id.instance_id().expect("instance"),
            SandboxPhase::Active,
            BackendKind::LinuxKvm,
            Some(MachineName::parse(format!("t-{TENANT}")).expect("label")),
            SandboxLiveness::Live,
        ));

    // Empty body mints an operation_id automatically.
    let ckpt = call(
        &runner,
        http::Method::POST,
        &format!("/api/v1/sandboxes/{id}/checkpoints"),
        "",
    )
    .await;
    assert_eq!(ckpt.status, 200);
    let ckpt_body = body_of(&ckpt);
    let ckpt_id = ckpt_body["checkpoint_id"]
        .as_str()
        .expect("checkpoint_id")
        .to_owned();
    assert_eq!(ckpt_body["sandbox_id"], id);

    // Fork works with only checkpoint_id (operation_id, image, and shape are optional).
    let forked = call(
        &runner,
        http::Method::POST,
        &format!("/api/v1/sandboxes/{id}/fork"),
        &format!(r#"{{"checkpoint_id":"{ckpt_id}"}}"#),
    )
    .await;
    assert_eq!(forked.status, 200);
    let forked_body = body_of(&forked);
    assert!(forked_body["id"].as_str().is_some());
    assert_eq!(forked_body["state"], "running");
    assert_eq!(engine.forks.load(Ordering::SeqCst), 1);

    // Deleting the source sandbox leaves the retained checkpoint forkable until explicitly deleted.
    let destroyed = call(
        &runner,
        http::Method::DELETE,
        &format!("/api/v1/sandboxes/{id}"),
        "",
    )
    .await;
    assert_eq!(destroyed.status, 200);

    let forked_after_destroy = call(
        &runner,
        http::Method::POST,
        &format!("/api/v1/sandboxes/{id}/fork"),
        &format!(r#"{{"checkpoint_id":"{ckpt_id}"}}"#),
    )
    .await;
    assert_eq!(forked_after_destroy.status, 200);
    assert_eq!(engine.forks.load(Ordering::SeqCst), 2);

    // Explicit DELETE /api/v1/checkpoints/{id} removes the checkpoint cleanly.
    let deleted = call(
        &runner,
        http::Method::DELETE,
        &format!("/api/v1/checkpoints/{ckpt_id}"),
        "",
    )
    .await;
    assert_eq!(deleted.status, 200);
    let deleted_body = body_of(&deleted);
    assert_eq!(deleted_body["deleted"], true);
    assert_eq!(deleted_body["state"], "absent");

    // Second delete returns 404.
    let deleted_again = call(
        &runner,
        http::Method::DELETE,
        &format!("/api/v1/checkpoints/{ckpt_id}"),
        "",
    )
    .await;
    assert_eq!(deleted_again.status, 404);
}

#[tokio::test]
async fn raw_binary_upload_streams_directly_without_multipart() {
    let engine = Arc::new(Engine::default());
    let runner = runner(&engine, r#""*""#, "null");

    let created = call(&runner, http::Method::POST, "/api/v1/sandboxes", "{}").await;
    assert_eq!(created.status, 201);
    let id = created_id(&created);

    let auth = format!("Bearer {TOKEN}");
    let raw = format!("/api/v1/sandboxes/{id}/fs/raw");
    assert!(matches!(
        runner.intake(&http::Method::PUT, &raw, Some(&auth)),
        Intake::Streamed { .. }
    ));
    // Without an admitted key the answer comes with the decision to leave the body unread, so
    // nothing asks about the key again and takes the unread body for an empty file.
    for key in [None, Some("Bearer msk_unknown")] {
        let Intake::Answered(refused) = runner.intake(&http::Method::PUT, &raw, key) else {
            panic!("an unadmitted upload must be answered with its body unread");
        };
        assert_eq!(refused.status, 401);
        assert!(
            refused
                .headers
                .iter()
                .any(|(name, _)| *name == "server-timing")
        );
    }

    let raw_req =
        |query: Option<&str>, body: Bytes, streamed: Option<StreamedBody>| RunnerRequest {
            method: http::Method::PUT,
            path: format!("/api/v1/sandboxes/{id}/fs/raw"),
            query: query.map(str::to_owned),
            authorization: Some(auth.clone()),
            body,
            received: Instant::now(),
            forwarded: false,
            upgrade: false,
            content_type: Some("application/octet-stream".to_owned()),
            content_encoding: None,
            accept_encoding: None,
            streamed,
        };

    // Stream two binary chunks directly into /workspace/blob.bin.
    let (feeder, streamed) = StreamedBody::channel();
    let (part1, part2) = (vec![0xde_u8; 32 * 1024], vec![0xad_u8; 16 * 1024]);
    let expected: Vec<u8> = part1.iter().chain(&part2).copied().collect();
    let feeding = tokio::spawn(async move {
        if let Some(tx) = feeder.wait().await {
            let _ = tx.send(Ok(Bytes::from(part1))).await;
            let _ = tx.send(Ok(Bytes::from(part2))).await;
        }
    });
    let uploaded = runner
        .handle(raw_req(
            Some("path=%2Fworkspace%2Fblob.bin"),
            Bytes::new(),
            Some(streamed),
        ))
        .await;
    feeding.await.expect("feeding");
    assert_eq!(uploaded.status, 201);
    let body = body_of(&uploaded);
    assert_eq!(body["success"], true);
    assert_eq!(body["file"]["filename"], "blob.bin");
    assert_eq!(body["file"]["size_bytes"], expected.len());
    assert_eq!(
        engine
            .guest
            .lock()
            .expect("guest")
            .file("/workspace/blob.bin"),
        Some(expected.as_slice())
    );

    // Missing path is refused with 400.
    let missing = runner
        .handle(raw_req(None, Bytes::from_static(b"hi"), None))
        .await;
    assert_eq!(missing.status, 400);

    // Oversized stream fault is refused with 413 and cleans up temporary sibling.
    let (feeder, streamed) = StreamedBody::channel();
    let feeding = tokio::spawn(async move {
        if let Some(tx) = feeder.wait().await {
            let _ = tx.send(Ok(Bytes::from_static(b"partial"))).await;
            let _ = tx.send(Err(BodyFault::TooLarge)).await;
        }
    });
    let oversized = runner
        .handle(raw_req(
            Some("path=%2Fworkspace%2Ftoo_big.bin"),
            Bytes::new(),
            Some(streamed),
        ))
        .await;
    feeding.await.expect("feeding");
    assert_eq!(oversized.status, 413);
    assert_eq!(
        engine
            .guest
            .lock()
            .expect("guest")
            .file("/workspace/too_big.bin"),
        None
    );
}
