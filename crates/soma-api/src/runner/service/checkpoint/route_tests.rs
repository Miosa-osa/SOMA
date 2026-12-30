//! The runner's checkpoint routes: who answers for a sandbox, how a refused capture is worded,
//! and the index beside the host's store.

use std::sync::{Arc, atomic::Ordering};

use soma_local::CheckpointFailure;

use crate::runner::{
    ids::SandboxId,
    keys::tests::TENANT,
    service::flow_tests::{Engine, body_of, call, created_id, runner},
};

async fn capture(runner: &super::Runner, id: &str) -> super::RunnerResponse {
    let path = format!("/api/v1/sandboxes/{id}/checkpoints");
    call(runner, http::Method::POST, &path, "").await
}

/// The forward of a call about another runner's sandbox can fail to be sent, and a `DELETE` the
/// owner never answered is this runner's to answer too. It used to look in its own index, find
/// nothing, and answer `404 CHECKPOINT_NOT_FOUND` for a checkpoint its owner still held.
#[tokio::test]
async fn a_delete_under_another_runners_sandbox_is_misdirected_not_missing() {
    let engine = Arc::new(Engine::default());
    let runner = runner(&engine, r#""*""#, "null");
    let foreign = SandboxId::mint('b');
    let path = format!("/api/v1/sandboxes/{foreign}/checkpoints/0123456789abcdef0123456789abcdef");

    for body in ["", r#"{"state_digest":"sha256:00"}"#] {
        let answered = call(&runner, http::Method::DELETE, &path, body).await;
        assert_eq!(answered.status, 421, "{body:?}");
        let answer = body_of(&answered);
        assert_eq!(answer["error"], "misdirected");
        assert_eq!(answer["runner_url"], "https://b.run-us.miosa.ai");
    }
}

/// A caller of the runner states no API version, so a cause the host names is told to it without
/// a code it may never have seen: the code every refused capture has always had, and the cause
/// beside it.
#[tokio::test]
async fn a_refused_capture_keeps_its_code_and_names_its_cause_in_details() {
    let engine = Arc::new(Engine::default());
    engine.checkpoint_enabled.store(true, Ordering::SeqCst);
    let runner = runner(&engine, r#""*""#, "null");
    let created = call(&runner, http::Method::POST, "/api/v1/sandboxes", "{}").await;
    let id = created_id(&created);

    for (failure, cause) in [
        (CheckpointFailure::Paused, Some("sandbox_paused")),
        (CheckpointFailure::MemoryPlugged, Some("memory_plugged")),
        (
            CheckpointFailure::VolumeNotAttached,
            Some("volume_not_attached"),
        ),
        (CheckpointFailure::CaptureRefused, None),
    ] {
        *engine.checkpoint_refusal.lock().expect("refusal") = Some(failure);
        let refused = capture(&runner, &id).await;
        assert_eq!(refused.status, 409);
        let error = &body_of(&refused)["error"];
        assert_eq!(error["code"], "checkpoint_refused", "{failure:?}");
        assert_eq!(error["retryable"], false);
        assert_eq!(error["details"]["cause"].as_str(), cause, "{failure:?}");
    }
}

/// A checkpoint can leave the host without the runner being asked, by the loopback listener's
/// discard for one. Its entry used to stay for the life of the process.
#[tokio::test]
async fn an_indexed_checkpoint_the_host_no_longer_holds_is_dropped_and_the_rest_are_kept() {
    let engine = Arc::new(Engine::default());
    engine.checkpoint_enabled.store(true, Ordering::SeqCst);
    let runner = runner(&engine, r#""*""#, "null");
    let mut checkpoints = Vec::new();
    for _ in 0..2 {
        let created = call(&runner, http::Method::POST, "/api/v1/sandboxes", "{}").await;
        let captured = capture(&runner, &created_id(&created)).await;
        assert_eq!(captured.status, 200);
        let id = body_of(&captured)["checkpoint_id"]
            .as_str()
            .map(str::to_owned);
        checkpoints.push(id.expect("checkpoint_id"));
    }
    let indexed = |checkpoint: &str| runner.checkpoints.get(TENANT, None, checkpoint).is_some();
    assert!(checkpoints.iter().all(|checkpoint| indexed(checkpoint)));

    let gone = &checkpoints[0];
    engine
        .checkpoints
        .lock()
        .expect("checkpoints")
        .retain(|stored, _| !stored.ends_with(gone.as_str()));
    runner.prune_checkpoints().await;

    assert!(!indexed(gone), "the host no longer holds it");
    assert!(indexed(&checkpoints[1]), "the host still holds it");
}

/// A facade outside this repository may capture and discard checkpoints and leave the listing
/// as the trait gives it. That default used to be an empty list, which the prune read as a host
/// that holds nothing: the first pass emptied the index, and a delete by id then answered `404
/// CHECKPOINT_NOT_FOUND` for a checkpoint the host still held.
#[tokio::test]
async fn a_facade_that_cannot_list_checkpoints_keeps_the_ones_indexed_through_it() {
    let engine = Arc::new(Engine::default());
    engine.checkpoint_enabled.store(true, Ordering::SeqCst);
    engine.checkpoints_unlisted.store(true, Ordering::SeqCst);
    let runner = runner(&engine, r#""*""#, "null");
    let created = call(&runner, http::Method::POST, "/api/v1/sandboxes", "{}").await;
    let captured = capture(&runner, &created_id(&created)).await;
    assert_eq!(captured.status, 200);
    let checkpoint = body_of(&captured)["checkpoint_id"]
        .as_str()
        .map(str::to_owned)
        .expect("checkpoint_id");

    runner.prune_checkpoints().await;

    let path = format!("/api/v1/checkpoints/{checkpoint}");
    let deleted = call(&runner, http::Method::DELETE, &path, "").await;
    assert_eq!(deleted.status, 200, "{:?}", body_of(&deleted));
    assert!(engine.checkpoints.lock().expect("checkpoints").is_empty());
}

/// A capture goes on when its client has gone. It used to be published and left out of the index,
/// so its owner was answered `404 CHECKPOINT_NOT_FOUND` when it deleted the checkpoint by id.
#[tokio::test]
async fn a_capture_whose_client_went_away_is_indexed_all_the_same() {
    let engine = Arc::new(Engine::default());
    engine.checkpoint_enabled.store(true, Ordering::SeqCst);
    let runner = runner(&engine, r#""*""#, "null");
    let created = call(&runner, http::Method::POST, "/api/v1/sandboxes", "{}").await;
    *engine.host_delay.lock().expect("delay") = std::time::Duration::from_millis(200);

    // Polled once, which starts the capture, and dropped.
    {
        let id = created_id(&created);
        let abandoned = capture(&runner, &id);
        tokio::select! {
            biased;
            _ = abandoned => panic!("the capture was still to end"),
            () = std::future::ready(()) => {}
        }
    }
    let published = || {
        let held = engine.checkpoints.lock().expect("checkpoints");
        held.values()
            .next()
            .map(|receipt| receipt.checkpoint_id.clone())
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let indexed = || {
        published().is_some_and(|id| runner.checkpoints.get(TENANT, None, id.as_str()).is_some())
    };
    while !indexed() {
        let waited = std::time::Instant::now() < deadline;
        assert!(waited, "published: {}", published().is_some());
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
}

/// The receipt stays as it was, because a caller here cannot say which members it knows.
#[tokio::test]
async fn what_the_guest_did_stands_beside_the_receipt() {
    let engine = Arc::new(Engine::default());
    engine.checkpoint_enabled.store(true, Ordering::SeqCst);
    let runner = runner(&engine, r#""*""#, "null");
    let created = call(&runner, http::Method::POST, "/api/v1/sandboxes", "{}").await;
    let path = format!("/api/v1/sandboxes/{}/checkpoints", created_id(&created));
    let body = |millis: u32| {
        format!(
            r#"{{"operation_id":"{}","flush_timeout_ms":{millis}}}"#,
            "c".repeat(32)
        )
    };

    let taken = call(&runner, http::Method::POST, &path, &body(300_000)).await;
    assert_eq!(taken.status, 200);
    let answer = body_of(&taken);
    assert_eq!(answer["guest"]["flush"], "written");
    assert_eq!(answer["guest"]["programs"], "frozen");
    assert!(answer["result"].get("guest").is_none());
    let refused = call(&runner, http::Method::POST, &path, &body(300_001)).await;
    assert_eq!(refused.status, 400);
}
