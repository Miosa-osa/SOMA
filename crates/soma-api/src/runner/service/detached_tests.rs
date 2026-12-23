//! A request that goes away mid-call does not take its sandbox with it.

use std::{future::Future as _, sync::Arc, time::Duration};

use super::{
    detached,
    flow_tests::{Engine, call, created_id, runner},
};

/// The window a channel leaves open: the work has ended and its result is on its way, and the
/// request is dropped before it is polled again. The result still reaches the paperwork.
#[tokio::test]
async fn a_result_the_request_never_took_is_still_handed_to_the_paperwork() {
    let orphans = Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = Arc::clone(&orphans);
    let mut request = Box::pin(detached::finish(async { 7_u8 }, move |result| {
        seen.lock().expect("orphans").push(result);
    }));
    // One poll starts the work; the request is then left unpolled while the work ends.
    let first = std::future::poll_fn(|context| {
        std::task::Poll::Ready(request.as_mut().poll(context).is_pending())
    })
    .await;
    assert!(first, "the work has not run yet");
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
    assert!(orphans.lock().expect("orphans").is_empty(), "not yet lost");
    drop(request);
    assert_eq!(*orphans.lock().expect("orphans"), vec![7]);
}

#[tokio::test]
async fn a_result_is_taken_once_by_the_request_that_waited_for_it() {
    let orphans = Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = Arc::clone(&orphans);
    let result = detached::finish(async { 7_u8 }, move |result| {
        seen.lock().expect("orphans").push(result);
    })
    .await;
    assert_eq!(result, Some(7));
    tokio::task::yield_now().await;
    assert!(orphans.lock().expect("orphans").is_empty());
}

#[tokio::test]
async fn a_command_whose_request_was_dropped_still_gives_its_sandbox_back() {
    let engine = Arc::new(Engine::default());
    let runner = runner(&engine, r#""*""#, "null");
    let created = call(&runner, http::Method::POST, "/api/v1/sandboxes", "{}").await;
    let id = created_id(&created);
    let exec = format!("/api/v1/sandboxes/{id}/exec");

    *engine.exec_delay.lock().expect("delay") = Duration::from_millis(300);
    let abandoned = tokio::time::timeout(
        Duration::from_millis(50),
        call(&runner, http::Method::POST, &exec, r#"{"command":"true"}"#),
    )
    .await;
    assert!(abandoned.is_err(), "the client left while the command ran");

    // The command the engine was already running ends, and its journal line is written with
    // nobody left to answer.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while runner.journal().written_offset() < 1 {
        assert!(tokio::time::Instant::now() < deadline, "no exec line");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    *engine.exec_delay.lock().expect("delay") = Duration::ZERO;
    let next = call(&runner, http::Method::POST, &exec, r#"{"command":"true"}"#).await;
    assert_eq!(next.status, 200, "the sandbox takes its next command");
    let destroyed = call(
        &runner,
        http::Method::DELETE,
        &format!("/api/v1/sandboxes/{id}"),
        "",
    )
    .await;
    assert_eq!(destroyed.status, 200, "and can be destroyed");
}
