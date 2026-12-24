//! What a sandbox between two states, and an ending that gave up waiting for its sandbox, answer
//! by the API version their caller stated (ADR 0091, ADR 0079).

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

/// The facade gives up a stop, a suspension or a destroy whose sandbox another operation still
/// holds. A caller that states the API version that added `turn_busy` to these routes is told
/// that, as a refusal it may repeat. A caller that states an earlier one, or none, matches on
/// what the same conflict answered before, and is still answered it.
#[test]
fn an_ending_the_facade_gave_up_waiting_for_is_answered_as_the_callers_version_names_it() {
    let path = format!("/v1/sandboxes/{FIXTURE_INSTANCE_ID}");
    let routes = ["stop", "suspend"].map(|verb| ("POST", format!("{path}/{verb}")));
    for (method, route) in routes.into_iter().chain([("DELETE", path.clone())]) {
        let answered = |request: &str| {
            let mut facade = FakeFacade::new(Mode::TurnBusy);
            let (status, body) = call(&mut facade, request);
            let error = &body["error"];
            (status, error["code"].clone(), error["retryable"].clone())
        };
        let before = (500, "state_store_failure".into(), true.into());
        assert_eq!(
            answered(&stating("1.16", method, &route, "")),
            (429, "turn_busy".into(), true.into()),
            "{route}"
        );
        assert_eq!(answered(&identified(method, &route, "")), before, "{route}");
        assert_eq!(
            answered(&stating("1.15", method, &route, "")),
            before,
            "{route}"
        );
    }
}
