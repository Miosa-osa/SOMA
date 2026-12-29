//! The create contract plan track T4 adds: an unknown field is refused by name, the 201 body
//! carries the server-side create time, and every field the platform defines still works.

use std::sync::{Arc, atomic::Ordering};

use crate::{
    clients::{create_when_ready, h2, h3_frames},
    control_plane::start_control_plane,
    facade::{Engine, opener},
    support::{TOKEN, config, eventually, scratch, snapshot, start_runner},
};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_create_names_an_unknown_field_instead_of_ignoring_it() {
    let (control_plane, state) = start_control_plane().await;
    let engine = Arc::new(Engine::default());
    let journal = scratch("contract");
    let handle = start_runner(config(control_plane, &journal, 900), opener(&engine)).await;
    let address = handle.address;
    eventually("the feed connection", || !state.connections().is_empty()).await;
    snapshot(&state, 1);

    // An allowed create is unchanged, and its body now carries the server-side create time.
    let created = create_when_ready(address, "").await;
    assert_eq!(created.status, 201, "{}", created.text);
    assert!(created.body["create_ms"].is_u64(), "{}", created.text);
    assert_eq!(engine.launches.load(Ordering::SeqCst), 1);

    // A misspelled top-level field is a 400 that names it, and never reaches the facade.
    let typo = h2(
        address,
        "POST",
        "/api/v1/sandboxes",
        Some(TOKEN),
        r#"{"size":"xs","runtime_profil":"soma"}"#,
    )
    .await;
    assert_eq!(typo.status, 400, "{}", typo.text);
    assert_eq!(typo.body["error"]["code"], "INVALID_PARAM");
    assert_eq!(typo.body["error"]["details"]["field"], "runtime_profil");
    assert!(
        typo.body["error"]["message"]
            .as_str()
            .expect("message")
            .contains("runtime_profil"),
        "{}",
        typo.text
    );
    assert_eq!(
        engine.launches.load(Ordering::SeqCst),
        1,
        "a refused create never launches"
    );

    // Every field the platform defines is still accepted while it asks for nothing.
    let allowed = h2(
        address,
        "POST",
        "/api/v1/sandboxes",
        Some(TOKEN),
        r#"{"size":"xs","wait":true,"response_format":"compact","persistent":false,"runtime_profile":"soma","project_id":"11111111-1111-4111-8111-111111111111","region":null,"tags":{},"metadata":{},"disk_size_mb":2048,"idle_timeout_sec":0,"agent_runtime_profile_id":null,"revision":null}"#,
    )
    .await;
    assert_eq!(allowed.status, 201, "{}", allowed.text);
    assert_eq!(engine.launches.load(Ordering::SeqCst), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_owner_label_comes_from_the_authenticated_tenant_never_from_the_request() {
    // The runner re-adopts a sandbox after a restart because its machine name is `t-<tenant>`, so a
    // caller who could choose that name could claim another tenant's sandbox.
    let (control_plane, state) = start_control_plane().await;
    let engine = Arc::new(Engine::default());
    let journal = scratch("label");
    let handle = start_runner(config(control_plane, &journal, 900), opener(&engine)).await;
    let address = handle.address;
    eventually("the feed connection", || !state.connections().is_empty()).await;
    snapshot(&state, 1);

    let created = create_when_ready(address, "").await;
    assert_eq!(created.status, 201, "{}", created.text);
    let names = engine.launched_names.lock().expect("names").clone();
    assert_eq!(
        names,
        [Some(format!("t-{}", crate::support::TENANT))],
        "the launch carries the authenticated tenant's label"
    );

    // A request that tries to name the machine is refused before it reaches the facade.
    let asked = h2(
        address,
        "POST",
        "/api/v1/sandboxes",
        Some(TOKEN),
        r#"{"name":"t-someone-elses-tenant"}"#,
    )
    .await;
    assert_eq!(asked.status, 400, "{}", asked.text);
    assert_eq!(asked.body["error"]["code"], "RUNNER_UNSUPPORTED_REQUEST");
    assert_eq!(
        engine.launches.load(Ordering::SeqCst),
        1,
        "a refused create never launches"
    );
}

/// An HTTP/3 DATA frame with no payload is not the end of a body (SOMA#211): the runner used to
/// answer on it, so a create went ahead on an empty body while the client was still sending.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_empty_http3_data_frame_does_not_end_the_body() {
    let (control_plane, state) = start_control_plane().await;
    let engine = Arc::new(Engine::default());
    let journal = scratch("contract-h3-frames");
    let handle = start_runner(config(control_plane, &journal, 900), opener(&engine)).await;
    let address = handle.address;
    eventually("the feed connection", || !state.connections().is_empty()).await;
    snapshot(&state, 1);
    let created = create_when_ready(address, "").await;
    assert_eq!(created.status, 201, "{}", created.text);
    assert_eq!(engine.launches.load(Ordering::SeqCst), 1);

    // The body that follows the empty frame is the one the runner judges: a misspelled field,
    // which an empty body would not have had.
    let typo = h3_frames(
        address,
        ("POST", "/api/v1/sandboxes"),
        TOKEN,
        &["", r#"{"size":"xs","runtime_profil":"soma"}"#],
    )
    .await;
    assert_eq!(typo.status, 400, "{}", typo.text);
    assert!(typo.text.contains("runtime_profil"), "{}", typo.text);
    assert_eq!(
        engine.launches.load(Ordering::SeqCst),
        1,
        "nothing was launched from the body's first frame"
    );
}
