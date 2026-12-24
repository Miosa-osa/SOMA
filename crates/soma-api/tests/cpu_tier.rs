//! Creating a sandbox with `cpu_tier` forwards `"shared"`, `"dedicated"`, and `"eco"` cleanly
//! and refuses invalid tier strings before reaching the engine.

#[allow(
    dead_code,
    reason = "each integration test uses a subset of the shared fixtures"
)]
mod support;

use soma::CpuTier;
use support::{Call, FakeFacade, Mode, call, identified};

/// The tier in the answer is the word of the request, so the answer alone proves nothing: the
/// launch the engine was asked for is held here too.
#[test]
fn creating_a_sandbox_forwards_eco_shared_and_dedicated_cpu_tiers() {
    for (body_json, expected, stated) in [
        // A create that names no tier is answered as it always was, with no tier member.
        (r#"{"image":"node:22"}"#, CpuTier::Shared, None),
        (
            r#"{"image":"node:22","cpu_tier":"shared"}"#,
            CpuTier::Shared,
            Some("shared"),
        ),
        (
            r#"{"image":"node:22","cpu_tier":"dedicated"}"#,
            CpuTier::Dedicated,
            Some("dedicated"),
        ),
        (
            r#"{"image":"node:22","cpu_tier":"eco"}"#,
            CpuTier::Eco,
            Some("eco"),
        ),
    ] {
        let mut facade = FakeFacade::new(Mode::Succeed);
        let request = identified("POST", "/v1/sandboxes", body_json);

        let (status, body) = call(&mut facade, &request);

        assert_eq!(status, 201, "{body_json}");
        assert_eq!(body["status"], "ok");
        assert_eq!(facade.calls, vec![Call::Launch]);
        assert_eq!(facade.launched_cpu_tier, expected, "{body_json}");
        assert_eq!(
            body["result"]
                .get("cpu_tier")
                .and_then(|tier| tier.as_str()),
            stated,
            "{body_json}"
        );
    }
}

#[test]
fn creating_a_sandbox_with_invalid_cpu_tier_refuses_before_launch() {
    let mut facade = FakeFacade::new(Mode::Succeed);
    let request = identified(
        "POST",
        "/v1/sandboxes",
        r#"{"image":"node:22","cpu_tier":"turbo"}"#,
    );

    let (status, body) = call(&mut facade, &request);

    assert_eq!(status, 400);
    assert!(facade.calls.is_empty());
    assert_eq!(body["error"]["code"], "invalid_input");
    assert_eq!(
        body["error"]["message"],
        "cpu_tier must be \"shared\", \"dedicated\", or \"eco\""
    );
}
