//! The machine a launch that answered an error may have left.

use std::sync::{Arc, atomic::Ordering};

use soma::{
    InstanceId, InstanceTurn, LaunchMachineRequest, MachineShape, ManagedFailure, MemoryStateStore,
    OciImage, OperationId, StateRecord, StateRevision, StateStore, StateStoreFailure,
    StateStoreFailureKind, StoredState,
};

use crate::runner::{
    ids::SandboxId,
    keys::tests::TENANT,
    service::{
        flow_tests::{Engine, body_of, call, runner},
        scope_tests::labelled,
    },
};

/// The engine's own test backend, so the failures below are ones a real engine produced.
#[allow(
    dead_code,
    unused_imports,
    unreachable_pub,
    reason = "the engine's test backend is shared whole and these tests use part of it"
)]
#[path = "../../../../../soma/tests/support/mod.rs"]
mod support;

use support::{Mode, TestBackend};

const CHECKPOINT: &str = "dddddddddddddddddddddddddddddddd";
const LAUNCH: &str = "cccccccccccccccccccccccccccccccc";

/// A store with room for the record of a launch that begins, and none for the one that ends it.
#[derive(Default)]
struct Full(MemoryStateStore);

impl StateStore for Full {
    fn create(
        &mut self,
        instance: &InstanceId,
        record: StateRecord,
    ) -> Result<StateRevision, StateStoreFailure> {
        self.0.create(instance, record)
    }
    fn load(&mut self, instance: &InstanceId) -> Result<Option<StoredState>, StateStoreFailure> {
        self.0.load(instance)
    }
    fn compare_exchange(
        &mut self,
        _: &InstanceId,
        _: StateRevision,
        _: StateRecord,
    ) -> Result<StateRevision, StateStoreFailure> {
        Err(StateStoreFailure::new(
            StateStoreFailureKind::CapacityExceeded,
        ))
    }
    fn release(
        &mut self,
        instance: &InstanceId,
        expected: StateRevision,
    ) -> Result<(), StateStoreFailure> {
        self.0.release(instance, expected)
    }
    fn list(&mut self) -> Result<Vec<InstanceId>, StateStoreFailure> {
        self.0.list()
    }
    fn turn(&self, instance: &InstanceId) -> Result<InstanceTurn, StateStoreFailure> {
        self.0.turn(instance)
    }
}

/// How a real engine fails a launch on a backend in `mode` over `store`.
fn failure(mode: Mode, store: impl StateStore) -> ManagedFailure {
    let mut engine = soma::Engine::with_state_store(TestBackend::new(mode).0, store);
    let request = LaunchMachineRequest::new(
        OperationId::new(LAUNCH).expect("operation"),
        InstanceId::new("1".repeat(32)).expect("instance"),
        OciImage::parse("node:22").expect("image"),
        MachineShape::new(1, 1_024, 8_192).expect("shape"),
    );
    engine
        .launch_machine(request)
        .expect_err("the launch fails")
}

/// The failures that may leave a machine: its record could not be written, or its rollback did not
/// finish.
fn leaving() -> [ManagedFailure; 2] {
    [
        failure(Mode::Happy, Full::default()),
        failure(Mode::RollbackIncomplete, MemoryStateStore::new()),
    ]
}

fn fail_next(engine: &Engine, failure: ManagedFailure) {
    *engine.launch_refusal.lock().expect("refusal") = Some(failure);
}

/// The host does not end such a machine for being idle and no record of the runner names it, so
/// it ran on until the service restarted, held memory and counted against nobody.
#[tokio::test]
async fn a_create_that_failed_leaves_no_machine() {
    for body in ["{}", r#"{"wait_ready":false}"#] {
        for left in leaving() {
            for held in [0, 1] {
                let engine = Arc::new(Engine::default());
                let runner = runner(&engine, r#""*""#, "null");
                engine.destroys_held.store(held, Ordering::SeqCst);
                fail_next(&engine, left.clone());
                call(&runner, http::Method::POST, "/api/v1/sandboxes", body).await;
                while runner.sandboxes().live() > 0 {
                    tokio::time::sleep(std::time::Duration::from_millis(2)).await;
                }
                runner.end_strays().await;
                runner.end_strays().await;
                let destroys = engine.destroys.load(Ordering::SeqCst);
                assert_eq!(destroys, 1, "{body} {held} {left:?}");
                assert_eq!(
                    engine.releases.load(Ordering::SeqCst),
                    1,
                    "stray destroy immediately releases its terminal record"
                );
            }
        }
    }
}

#[tokio::test]
async fn destroying_a_runner_sandbox_immediately_releases_its_terminal_record() {
    let engine = Arc::new(Engine::default());
    let runner = runner(&engine, r#""*""#, "null");
    let created = call(&runner, http::Method::POST, "/api/v1/sandboxes", "{}").await;
    assert_eq!(created.status, 201);
    let id = body_of(&created)["id"].as_str().expect("id").to_owned();
    let deleted = call(
        &runner,
        http::Method::DELETE,
        &format!("/api/v1/sandboxes/{id}"),
        "",
    )
    .await;
    assert_eq!(deleted.status, 200);
    assert_eq!(engine.destroys.load(Ordering::SeqCst), 1);
    assert_eq!(engine.releases.load(Ordering::SeqCst), 1);
}

/// A launch whose rollback finished has nothing to destroy.
#[tokio::test]
async fn a_create_that_released_its_machine_is_not_destroyed() {
    let engine = Arc::new(Engine::default());
    let runner = runner(&engine, r#""*""#, "null");
    fail_next(
        &engine,
        failure(Mode::LaunchFailure, MemoryStateStore::new()),
    );
    let failed = call(&runner, http::Method::POST, "/api/v1/sandboxes", "{}").await;
    assert_eq!(failed.status, 503);
    runner.end_strays().await;
    assert_eq!(engine.destroys.load(Ordering::SeqCst), 0);
}

/// A fork, and a restore of a sandbox this runner has no record of, forget the sandbox when they
/// fail. A restore of one it does record leaves the machine to that record, which its owner can
/// destroy or restore again, and a store that could not be read says nothing was built.
#[tokio::test]
async fn a_failed_fork_or_restore_leaves_no_machine_that_nothing_records() {
    let unread = ManagedFailure::StateStore(StateStoreFailureKind::Unavailable);
    let [unpublished, unreleased] = leaving();
    for (route, recorded, failure, expected) in [
        ("fork", true, unpublished.clone(), 1),
        ("fork", true, unreleased.clone(), 1),
        ("restore", false, unpublished.clone(), 1),
        ("restore", false, unreleased, 1),
        ("restore", false, unread, 0),
        ("restore", true, unpublished, 0),
    ] {
        let engine = Arc::new(Engine::default());
        engine.checkpoint_enabled.store(true, Ordering::SeqCst);
        let first = runner(&engine, r#""*""#, "null");
        let created = call(&first, http::Method::POST, "/api/v1/sandboxes", "{}").await;
        let id = body_of(&created)["id"].as_str().expect("id").to_owned();
        let id = SandboxId::parse(&id).expect("id");
        let listed = labelled(&id, TENANT);
        engine.listed.lock().expect("listed").push(listed);
        let path = format!("/api/v1/sandboxes/{id}");
        let captured = call(
            &first,
            http::Method::POST,
            &format!("{path}/checkpoints"),
            &format!(r#"{{"operation_id":"{CHECKPOINT}"}}"#),
        )
        .await;
        assert_eq!(captured.status, 200);
        let restarted = runner(&engine, r#""*""#, "null");
        let serving = if recorded { &first } else { &restarted };
        let live = serving.sandboxes().live();

        fail_next(&engine, failure.clone());
        let mut body = serde_json::json!({"operation_id": LAUNCH, "checkpoint_id": CHECKPOINT});
        if route == "restore" {
            body["image"] = "node:22".into();
            body["shape"] = serde_json::json!(MachineShape::new(1, 1_024, 8_192).expect("shape"));
        }
        let path = format!("{path}/{route}");
        let failed = call(serving, http::Method::POST, &path, &body.to_string()).await;
        assert!(failed.status >= 500, "{route} {}", failed.status);
        let destroys = engine.destroys.load(Ordering::SeqCst);
        assert_eq!(destroys, expected, "{route} {recorded} {failure:?}");
        assert_eq!(serving.sandboxes().live(), live, "{route} {recorded}");
    }
}
