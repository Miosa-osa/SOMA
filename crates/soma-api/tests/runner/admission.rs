//! The runner counts against the bounds it is started with.
//!
//! The service starts its runner with the admission its loopback listener counts against,
//! because both lease facades from one pool. This drives `runner::spawn`, the entry point the
//! service's `main` calls, with bounds sized for a small pool, and shows a caller's destroy
//! taking one of its tenant's places among them. A runner that counted against bounds of its
//! own, or whose destroys took no place, would let the second destroy below through.

use std::{
    num::NonZeroUsize,
    sync::{Arc, atomic::Ordering, mpsc},
};

use crate::{
    clients::{create_when_ready, h2},
    control_plane::start_control_plane,
    facade::{Engine, opener},
    support::{TOKEN, config, eventually, scratch, snapshot, start_runner_sharing},
};

/// A pool of sixteen facades leaves one tenant a single place for destroys.
const WORKERS: usize = 16;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_destroy_takes_one_of_its_tenants_places_in_the_admission_the_runner_was_given() {
    let (control_plane, state) = start_control_plane().await;
    let engine = Arc::new(Engine::default());
    let limit = NonZeroUsize::new(8).expect("a positive constant");
    let admission = soma_api::CreateAdmission::new(limit).with_workers(WORKERS);
    let journal = scratch("admission");
    let runner = start_runner_sharing(
        config(control_plane, &journal, 900),
        opener(&engine),
        admission,
    )
    .await;
    let address = runner.address;
    eventually("the feed", || !state.connections().is_empty()).await;
    snapshot(&state, 1);
    let create = r#"{"size":"xs","wait":true,"persistent":false,"runtime_profile":"soma"}"#;
    let mut ids = Vec::new();
    for _ in 0..2 {
        let created = create_when_ready(address, create).await;
        ids.push(created.body["id"].as_str().expect("id").to_owned());
    }
    let path = |id: &str| format!("/api/v1/sandboxes/{id}");

    // The first destroy reaches the host and waits there.
    let (release, gate) = mpsc::channel();
    *engine.destroy_gate.lock().expect("gate") = Some(gate);
    let held = path(&ids[0]);
    let first = tokio::spawn(async move { h2(address, "DELETE", &held, Some(TOKEN), "").await });
    eventually("the first destroy to reach the host", || {
        engine.destroys.load(Ordering::SeqCst) == 1
    })
    .await;

    let refused = h2(address, "DELETE", &path(&ids[1]), Some(TOKEN), "").await;
    assert_eq!(refused.status, 429, "{}", refused.text);
    assert_eq!(refused.body["error"]["code"], "TENANT_BUSY");
    assert_eq!(refused.body["error"]["retryable"], true);
    assert_eq!(engine.destroys.load(Ordering::SeqCst), 1, "no facade taken");

    // The place comes back with the first destroy, and the refused sandbox was left as it was.
    release.send(()).expect("the first destroy goes on");
    assert_eq!(first.await.expect("the first destroy").status, 200);
    let mut again = h2(address, "DELETE", &path(&ids[1]), Some(TOKEN), "").await;
    for _ in 0..100 {
        if again.status != 429 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        again = h2(address, "DELETE", &path(&ids[1]), Some(TOKEN), "").await;
    }
    assert_eq!(again.status, 200, "{}", again.text);
    assert_eq!(engine.destroys.load(Ordering::SeqCst), 2);
}
