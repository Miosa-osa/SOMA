//! A destroy that gave up waiting for a sandbox another operation still held.

use std::sync::{Arc, atomic::Ordering};

use super::{
    super::flow_tests::{Engine, body_of, call, reap_until_destroyed, runner},
    id_of,
};

/// The facade gives up after a bounded wait with the store's conflict. That is a sandbox in use,
/// not a destroy whose outcome is unknown: it is answered as the busy sandbox it is, stays
/// recorded, and the same destroy sent again ends it.
#[tokio::test]
async fn a_destroy_that_gave_up_waiting_is_answered_busy_and_finished_by_its_repeat() {
    let engine = Arc::new(Engine::default());
    engine.destroys_held.store(1, Ordering::SeqCst);
    let runner = runner(&engine, r#""*""#, "null");
    let id = id_of(&call(&runner, http::Method::POST, "/api/v1/sandboxes", "{}").await);
    let path = format!("/api/v1/sandboxes/{id}");

    let held = call(&runner, http::Method::DELETE, &path, "").await;
    assert_eq!(held.status, 409);
    let error = &body_of(&held)["error"];
    assert_eq!(error["code"], "SANDBOX_BUSY");
    assert_eq!(error["retryable"], true);
    assert_eq!(held.journal.expect("a destroy is paperwork").status, 409);
    assert_eq!(runner.sandboxes().live(), 1, "it still holds its machine");

    let repeated = call(&runner, http::Method::DELETE, &path, "").await;
    assert_eq!(repeated.status, 200);
    assert_eq!(engine.destroys.load(Ordering::SeqCst), 1);
    assert_eq!(runner.sandboxes().live(), 0);
}

/// The reaper's destroy gives up the same way, and the next sweep tries again.
#[tokio::test]
async fn an_expired_sandbox_whose_destroy_gave_up_is_ended_by_a_later_sweep() {
    let engine = Arc::new(Engine::default());
    engine.destroys_held.store(1, Ordering::SeqCst);
    let runner = runner(&engine, r#""*""#, "null");
    let body = r#"{"timeout_sec":1}"#;
    let created = call(&runner, http::Method::POST, "/api/v1/sandboxes", body).await;
    assert_eq!(created.status, 201);

    reap_until_destroyed(&runner, &engine).await;

    assert_eq!(engine.destroys_held.load(Ordering::SeqCst), 0);
    assert_eq!(runner.sandboxes().live(), 0);
}
