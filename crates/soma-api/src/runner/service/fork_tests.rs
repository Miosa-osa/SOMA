//! What a fork launches with when the caller leaves its image or shape out, and the place for a
//! create that every route starting a machine holds until its launch has ended.

use std::{
    sync::{Arc, atomic::Ordering, mpsc},
    time::{Duration, Instant},
};

use soma::{LaunchMachineRequest, MachineName, MachineShape, OciImage, OperationId};

use crate::runner::{
    ids::SandboxId,
    keys::tests::TENANT,
    service::{
        Runner,
        flow_tests::{Engine, body_of, call, created_id, runner},
        scope_tests::labelled,
    },
};

const CHECKPOINT: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const FORK: &str = "cccccccccccccccccccccccccccccccc";

fn operation(id: &str) -> OperationId {
    OperationId::new(id).expect("operation")
}

/// A sandbox of [`TENANT`] the store lists, created with `body`, and its checkpoint.
async fn captured(engine: &Engine, runner: &Runner, body: &str) -> SandboxId {
    engine.checkpoint_enabled.store(true, Ordering::SeqCst);
    let created = call(runner, http::Method::POST, "/api/v1/sandboxes", body).await;
    assert_eq!(created.status, 201, "{:?}", body_of(&created));
    let id = SandboxId::parse(&created_id(&created)).expect("id");
    let listed = labelled(&id, TENANT);
    engine.listed.lock().expect("listed").push(listed);
    let captured = call(
        runner,
        http::Method::POST,
        &format!("/api/v1/sandboxes/{id}/checkpoints"),
        &format!(r#"{{"operation_id":"{CHECKPOINT}"}}"#),
    )
    .await;
    assert_eq!(captured.status, 200);
    id
}

/// Forks `source` stating no shape, and `image` when one is given, and answers what reached
/// the engine.
async fn forked(
    engine: &Engine,
    runner: &Runner,
    source: &SandboxId,
    image: Option<&str>,
) -> LaunchMachineRequest {
    let body = serde_json::json!({
        "checkpoint_id": CHECKPOINT, "operation_id": FORK, "image": image,
    });
    let answered = call(
        runner,
        http::Method::POST,
        &format!("/api/v1/sandboxes/{source}/fork"),
        &body.to_string(),
    )
    .await;
    assert_eq!(answered.status, 200, "{:?}", body_of(&answered));
    let mut reached = engine.forked.lock().expect("forked");
    reached.pop().expect("a fork reached the engine")
}

fn launch(source: &SandboxId, image: &str, shape: MachineShape) -> LaunchMachineRequest {
    let destination = source.fork(TENANT, &operation(FORK));
    LaunchMachineRequest::new(
        operation(FORK),
        destination.instance_id().expect("instance"),
        OciImage::parse(image).expect("image"),
        shape,
    )
    .with_ephemeral_writeback(true)
    .with_name(MachineName::parse(format!("t-{TENANT}")).expect("name"))
}

/// A runner whose operator maps the name `python:3.12` to another reference.
fn mapping_runner(engine: &Arc<Engine>) -> Runner {
    let mut runner = runner(engine, r#""*""#, "null");
    let mut config = (*runner.config).clone();
    let images = &mut config.launch.image_generations;
    images.insert("python:3.12".to_owned(), "docker.io/acme/py:1".to_owned());
    runner.config = Arc::new(config);
    runner
}

/// The runner indexed every checkpoint under its own configured image and shape, and the engine
/// admits a fork only for what the source was launched with, so a fork of a sandbox created with
/// another `size` or `image` was refused `409` unless the caller restated both.
#[tokio::test]
async fn a_fork_takes_the_shape_and_image_its_source_was_launched_with() {
    let engine = Arc::new(Engine::default());
    let first = mapping_runner(&engine);
    let large = MachineShape::new(8, 16 * 1024, 20 * 1024).expect("shape");
    *engine.recorded_shape.lock().expect("shape") = Some(large.clone());

    let source = captured(&engine, &first, r#"{"image":"python:3.12"}"#).await;
    let reached = forked(&engine, &first, &source, None).await;
    assert_eq!(
        reached,
        launch(&source, "docker.io/acme/py:1", large.clone())
    );

    // A restarted runner reads the checkpoint back, and the shape is still the record's. The
    // image is not on record, so one left out is the configured one: see the test below.
    let restarted = runner(&engine, r#""*""#, "null");
    assert!(restarted.recover_sandboxes().await);
    let reached = forked(&engine, &restarted, &source, None).await;
    assert_eq!(reached, launch(&source, "docker.io/library/node:22", large));
}

/// A create reads `image` through the operator's map and a fork and a restore did not, so after
/// a restart the one name the caller knows reached the engine unmapped, and was refused.
#[tokio::test]
async fn a_fork_and_a_restore_read_a_stated_image_as_the_create_did() {
    let engine = Arc::new(Engine::default());
    let source = captured(
        &engine,
        &mapping_runner(&engine),
        r#"{"image":"python:3.12"}"#,
    )
    .await;
    let restarted = mapping_runner(&engine);
    assert!(restarted.recover_sandboxes().await);
    let shape = restarted.config.launch.shape.clone();
    // The exact reference is no name a create takes, and launches as it is written.
    for (stated, launched) in [
        ("python:3.12", "docker.io/acme/py:1"),
        ("docker.io/acme/py:1", "docker.io/acme/py:1"),
        ("docker.io/acme/other:2", "docker.io/acme/other:2"),
    ] {
        let reached = forked(&engine, &restarted, &source, Some(stated)).await;
        assert_eq!(reached, launch(&source, launched, shape.clone()));

        let body = serde_json::json!({
            "operation_id": FORK, "checkpoint_id": CHECKPOINT, "image": stated, "shape": shape,
        });
        let path = format!("/api/v1/sandboxes/{source}/restore");
        let restored = call(&restarted, http::Method::POST, &path, &body.to_string()).await;
        assert_eq!(restored.status, 200, "{:?}", body_of(&restored));
        let image = OciImage::parse(launched).expect("image");
        let expected = LaunchMachineRequest::new(
            operation(FORK),
            source.instance_id().expect("instance"),
            image.clone(),
            shape.clone(),
        )
        .with_name(MachineName::parse(format!("t-{TENANT}")).expect("name"));
        let reached = engine.restored.lock().expect("restored").pop();
        assert_eq!(reached, Some(expected));
        // A later fork that leaves the image out takes the one that was launched.
        assert_eq!(restarted.sandboxes.image_of(&source), Some(image));
    }
}

/// Waits, within a bound, until the runner has its one place for a create back.
async fn place_returned(runner: &Runner) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while runner.admission.available_permits() == 0 {
        assert!(Instant::now() < deadline, "the place never came back");
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
}

/// The place belonged to the request, so an early answer, or a client that went away, freed it
/// while the launch ran on, and a caller doing either started machines past the limit.
#[tokio::test]
async fn a_launch_holds_its_create_place_after_its_request_has_gone() {
    let engine = Arc::new(Engine::default());
    let mut runner = runner(&engine, r#""*""#, "null");
    let source = captured(&engine, &runner, "").await;
    runner.admission = Arc::new(tokio::sync::Semaphore::new(1));

    let create = "/api/v1/sandboxes".to_owned();
    let fork = format!("/api/v1/sandboxes/{source}/fork");
    let restore = format!("/api/v1/sandboxes/{source}/restore");
    let shape = serde_json::to_value(MachineShape::new(1, 512, 2_048).expect("shape"));
    let restore_body = serde_json::json!({
        "operation_id": FORK, "checkpoint_id": CHECKPOINT, "image": "node:22",
        "shape": shape.expect("encodes"),
    });
    for (path, body) in [
        (&create, r#"{"wait_ready":false}"#.to_owned()),
        (&create, "{}".to_owned()),
        (&fork, format!(r#"{{"checkpoint_id":"{CHECKPOINT}"}}"#)),
        (&restore, restore_body.to_string()),
    ] {
        let (release, gate) = mpsc::channel();
        *engine.launch_gate.lock().expect("gate") = Some(gate);
        {
            // Answered early, or dropped by its client once its launch is held.
            let request = call(&runner, http::Method::POST, path, &body);
            let launched = async {
                while engine.launch_gate.lock().expect("gate").is_some() {
                    tokio::time::sleep(Duration::from_millis(2)).await;
                }
            };
            tokio::pin!(request);
            tokio::select! {
                answered = &mut request => assert_eq!(answered.status, 201, "{path} {body}"),
                () = launched => {}
            }
        }

        let refused = call(&runner, http::Method::POST, &create, "").await;
        assert_eq!(refused.status, 429, "{path} {body}: the launch still runs");

        release.send(()).expect("the launch is still held");
        place_returned(&runner).await;
    }
    let served = call(&runner, http::Method::POST, &create, "").await;
    assert_eq!(served.status, 201);
}
