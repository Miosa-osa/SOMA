//! A control plane that acknowledges a journal batch and stores none of it.

use std::{
    sync::{Arc, atomic::Ordering},
    time::Duration,
};

use crate::{
    clients::create_when_ready,
    control_plane::start_control_plane,
    facade::{Engine, opener},
    support::{config, eventually, scratch, snapshot, start_runner},
};

/// A `200 {"acked":0}` is a failed delivery: the shipper backs off before it posts the batch
/// again, and posts it from its first line once the control plane stores lines.
///
/// The backoff starts at 250 milliseconds and doubles, so posts leave at about 0, 0.25, 0.75 and
/// 1.75 seconds. A shipper that took the answer for progress posts as fast as loopback allows,
/// which is thousands of times in the window measured here.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_acknowledgement_that_stores_nothing_is_backed_off_and_then_resent() {
    let (control_plane, state) = start_control_plane().await;
    state.dropping.store(true, Ordering::SeqCst);
    let engine = Arc::new(Engine::default());
    let journal = scratch("stall");
    let handle = start_runner(config(control_plane, &journal, 900), opener(&engine)).await;
    eventually("the feed connection", || !state.connections().is_empty()).await;
    snapshot(&state, 1);
    let created = create_when_ready(handle.address, "").await;
    assert_eq!(created.status, 201);

    eventually("the first post", || state.posts.load(Ordering::SeqCst) > 0).await;
    tokio::time::sleep(Duration::from_millis(1_500)).await;
    let posts = state.posts.load(Ordering::SeqCst);
    assert!(
        posts <= 6,
        "{posts} posts in 1.5 seconds of a control plane that stores nothing"
    );
    assert!(state.journal().is_empty());

    state.dropping.store(false, Ordering::SeqCst);
    eventually("the journal to ship from its first line", || {
        state.journal().contains_key(&1)
    })
    .await;
}
