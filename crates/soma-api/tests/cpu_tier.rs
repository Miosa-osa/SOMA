//! The CPU tier a create names, through the HTTP surface.

#[allow(
    dead_code,
    reason = "each integration test uses a subset of the shared fixtures"
)]
mod support;

use support::{Call, FakeFacade, Mode, call, identified};

/// The tier in the answer is the word of the request, so the answer alone proves nothing: what
/// is held here is the launch the engine was asked for.
#[test]
fn creating_an_eco_sandbox_asks_the_engine_for_the_eco_tier() {
    let mut facade = FakeFacade::new(Mode::Succeed);
    for (tier, eco, stated) in [
        (r#","cpu_tier":"eco""#, true, Some("eco")),
        (r#","cpu_tier":"dedicated""#, false, Some("dedicated")),
        (r#","cpu_tier":"shared""#, false, Some("shared")),
        // A create that names no tier is answered as it always was, with no tier member.
        ("", false, None),
    ] {
        facade.calls.clear();
        facade.launched_eco.clear();
        let create = format!(r#"{{"image":"node:22"{tier}}}"#);

        let (status, body) = call(&mut facade, &identified("POST", "/v1/sandboxes", &create));

        assert_eq!(status, 201, "{create}");
        assert_eq!(facade.calls, vec![Call::Launch], "{create}");
        assert_eq!(facade.launched_eco, vec![eco], "{create}");
        assert_eq!(
            body["result"]
                .get("cpu_tier")
                .and_then(|tier| tier.as_str()),
            stated,
            "{create}"
        );
    }
}

#[test]
fn a_tier_this_service_does_not_know_launches_nothing() {
    let mut facade = FakeFacade::new(Mode::Succeed);
    let create = r#"{"image":"node:22","cpu_tier":"economy"}"#;

    let (status, body) = call(&mut facade, &identified("POST", "/v1/sandboxes", create));

    assert_eq!(
        (status, &body["error"]["code"]),
        (400, &"invalid_input".into())
    );
    assert!(
        facade.calls.is_empty(),
        "nothing was launched as another tier"
    );
}
