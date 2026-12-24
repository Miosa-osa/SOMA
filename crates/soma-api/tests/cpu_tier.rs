//! The CPU tier a create names, through the HTTP surface.

#[allow(
    dead_code,
    reason = "each integration test uses a subset of the shared fixtures"
)]
mod support;

use support::{Call, FakeFacade, Mode, call, identified};

#[test]
fn creating_an_eco_sandbox_launches_it_and_states_the_tier_back() {
    let mut facade = FakeFacade::new(Mode::Succeed);
    let eco = identified(
        "POST",
        "/v1/sandboxes",
        r#"{"image":"node:22","cpu_tier":"eco"}"#,
    );

    let (status, body) = call(&mut facade, &eco);

    assert_eq!(status, 201);
    assert_eq!(facade.calls, vec![Call::Launch]);
    assert_eq!(body["result"]["cpu_tier"], "eco");

    // A create that names no tier is answered as it always was, with no tier member.
    let plain = identified("POST", "/v1/sandboxes", r#"{"image":"node:22"}"#);
    let (_, body) = call(&mut facade, &plain);
    assert!(body["result"].get("cpu_tier").is_none());
}
