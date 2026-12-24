//! What a sandbox between two states answers, by the API version its caller stated (ADR 0091).

#[allow(
    dead_code,
    reason = "each integration test uses a subset of the shared fixtures"
)]
mod support;

use support::{FIXTURE_INSTANCE_ID, FakeFacade, Mode, call, identified, stating};

/// A caller written before `operation_in_progress` existed matches on `state_conflict`, so it is
/// still sent that. Only a caller that states 1.16 or later has said it knows the new code.
#[test]
fn a_sandbox_between_two_states_is_named_as_the_callers_api_version_names_it() {
    let path = format!("/v1/sandboxes/{FIXTURE_INSTANCE_ID}");
    let answered = |request: &str| {
        let mut facade = FakeFacade::new(Mode::BetweenStates);
        let (status, body) = call(&mut facade, request);
        let error = &body["error"];
        (status, error["code"].clone(), error["retryable"].clone())
    };
    let before = (409, "state_conflict".into(), false.into());
    let since = (409, "operation_in_progress".into(), true.into());

    assert_eq!(
        answered(&identified("GET", &path, "")),
        before,
        "none stated"
    );
    for stated in ["1", "1.0", "1.15"] {
        assert_eq!(
            answered(&stating(stated, "GET", &path, "")),
            before,
            "{stated}"
        );
    }
    assert_eq!(answered(&stating("1.16", "GET", &path, "")), since);
    // The answer to one caller does not outlive its request on the thread that served it.
    assert_eq!(
        answered(&identified("GET", &path, "")),
        before,
        "none stated"
    );
}
