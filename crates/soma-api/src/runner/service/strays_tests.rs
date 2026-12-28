//! Who ends a runner's machine: the runner alone, and until it is gone.

use std::{
    sync::{Arc, atomic::Ordering, mpsc},
    time::{Duration, Instant},
};

mod left_machines;

use super::flow_tests::{Engine, call, runner};
use crate::runner::{idle::Lifetime, ids::SandboxId, sandboxes::Owner};

/// The machine's own host ends one nobody addresses for half an hour, whatever lifetime the
/// create was answered with, unless the launch asks it not to.
#[tokio::test]
async fn a_created_machine_is_not_left_for_its_host_to_end_when_idle() {
    let engine = Arc::new(Engine::default());
    let runner = runner(&engine, r#""*""#, "null");
    for body in [
        r#"{"timeout_sec":0}"#,
        r#"{"timeout_sec":7200}"#,
        r#"{"timeout_sec":7200,"wait_ready":false}"#,
    ] {
        let created = call(&runner, http::Method::POST, "/api/v1/sandboxes", body).await;
        assert_eq!(created.status, 201, "{body}");
        while engine.launched.lock().expect("launched").is_empty() {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        let launched = engine.launched.lock().expect("launched").pop();
        assert!(launched.expect("a launch").keep_alive(), "{body}");
    }
}

/// Nothing records such a machine and its host does not end it, so one failed destroy must not
/// be the last.
#[tokio::test]
async fn an_abandoned_machine_whose_destroy_failed_is_destroyed_by_a_later_sweep() {
    let engine = Arc::new(Engine::default());
    engine.destroys_held.store(1, Ordering::SeqCst);
    let (release, gate) = mpsc::channel();
    *engine.launch_gate.lock().expect("gate") = Some(gate);
    let runner = runner(&engine, r#""*""#, "null");
    let create = call(&runner, http::Method::POST, "/api/v1/sandboxes", "{}");
    let left = tokio::time::timeout(Duration::from_millis(200), create).await;
    assert!(left.is_err(), "the client left while the launch ran");
    release.send(()).expect("the launch ends");
    let deadline = Instant::now() + Duration::from_secs(10);
    while runner.sandboxes().live() > 0 && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    assert_eq!(engine.destroys_held.load(Ordering::SeqCst), 0);
    assert_eq!(engine.destroys.load(Ordering::SeqCst), 0, "it failed");

    runner.end_strays().await;
    assert_eq!(engine.destroys.load(Ordering::SeqCst), 1);
    runner.end_strays().await;
    assert_eq!(engine.destroys.load(Ordering::SeqCst), 1, "and only once");
}

/// A sweep destroys whatever runs under the identity, so nothing new may run under it before.
#[test]
fn an_identity_whose_machine_is_still_to_be_destroyed_is_not_recorded_again() {
    let engine = Arc::new(Engine::default());
    let runner = runner(&engine, r#""*""#, "null");
    let sandboxes = runner.sandboxes();
    let id = SandboxId::mint(runner.config.host_tag);
    let owner = Owner {
        tenant_id: "t".to_owned(),
        key_id: None,
        project_id: None,
        scope_id: None,
        created: Instant::now(),
        slot: Arc::default(),
    };
    let lifetime = Lifetime::from_seconds(60, None);

    sandboxes.left_running(&id);
    assert!(!sandboxes.reserve_restore(id.clone(), owner.clone(), lifetime));
    assert!(!sandboxes.recover(id.clone(), owner.clone(), lifetime, || {}));
    sandboxes.stray_gone(&id);
    assert!(sandboxes.reserve_restore(id, owner, lifetime));
}
