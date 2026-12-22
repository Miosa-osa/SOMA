//! Creating a sandbox with `keep_alive` forwards the opt-in and defaults to false when omitted.

#[allow(
    dead_code,
    reason = "each integration test uses a subset of the shared fixtures"
)]
mod support;

use support::{FakeFacade, Mode, call, identified};

#[test]
fn creating_a_sandbox_without_keep_alive_defaults_to_false() {
    let mut facade = FakeFacade::new(Mode::Succeed);
    let request = identified("POST", "/v1/sandboxes", r#"{"image":"node:22"}"#);

    let (status, body) = call(&mut facade, &request);

    assert_eq!(status, 201);
    assert_eq!(body["status"], "ok");
    assert!(!facade.launched_keep_alive);
}

#[test]
fn creating_a_sandbox_with_keep_alive_true_forwards_flag_to_facade() {
    let mut facade = FakeFacade::new(Mode::Succeed);
    let request = identified(
        "POST",
        "/v1/sandboxes",
        r#"{"image":"node:22","keep_alive":true}"#,
    );

    let (status, body) = call(&mut facade, &request);

    assert_eq!(status, 201);
    assert_eq!(body["status"], "ok");
    assert!(facade.launched_keep_alive);
}
