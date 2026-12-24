//! What a sandbox between two states, and an ending that gave up waiting for its sandbox, answer
//! by the API version their caller stated (ADR 0091, ADR 0115).

#[allow(
    dead_code,
    reason = "each integration test uses a subset of the shared fixtures"
)]
mod support;

use std::sync::mpsc::channel;

use support::{FIXTURE_INSTANCE_ID, FakeFacade, Mode, call, identified, stating};

/// A caller written before `operation_in_progress` existed matches on `state_conflict`, so it is
/// still sent that. Only a caller that states 1.18 or later has said it knows the new code.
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
    for stated in ["1", "1.0", "1.16", "1.17"] {
        assert_eq!(
            answered(&stating(stated, "GET", &path, "")),
            before,
            "{stated}"
        );
    }
    assert_eq!(answered(&stating("1.18", "GET", &path, "")), since);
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
            answered(&stating("1.18", method, &route, "")),
            (429, "turn_busy".into(), true.into()),
            "{route}"
        );
        assert_eq!(answered(&identified(method, &route, "")), before, "{route}");
        assert_eq!(
            answered(&stating("1.17", method, &route, "")),
            before,
            "{route}"
        );
    }
}

/// Before it suspends, the service asks the machine's host to give the sandbox its default size
/// back. A second suspension that asked it too would wait there behind the first, holding a
/// facade, and be refused for the size the first gives back.
#[test]
fn a_second_suspension_is_refused_before_the_host_is_asked_while_one_is_at_work() {
    // Not the fixture's: another test of this file suspends that one at the same time.
    let path = format!("/v1/sandboxes/{}/suspend", "5".repeat(32));
    let sent = |id: &str| {
        let body = format!(r#"{{"operation_id":"{}"}}"#, id.repeat(32));
        stating("1.18", "POST", &path, &body)
    };
    let others = [sent("a"), sent("b")];
    let sent = sent("a");
    let (answer, answered) = channel();
    let mut first = FakeFacade::new(Mode::Succeed);
    first.resize_meanwhile = Some(Box::new(move || {
        for other in others {
            let mut facade = FakeFacade::new(Mode::Succeed);
            let refused = call(&mut facade, &other);
            answer
                .send((refused, facade.calls.len()))
                .expect("the test waits");
        }
    }));

    let _ended = call(&mut first, &sent);
    for _sent in ["the repeat", "another suspension"] {
        let ((status, body), asked) = answered.recv().expect("the first asked its host");
        assert_eq!(status, 429, "{body}");
        assert_eq!(body["error"]["code"], "turn_busy");
        assert_eq!(body["error"]["retryable"], true);
        assert_eq!(asked, 0, "the host was not asked again");
    }

    let mut again = FakeFacade::new(Mode::Succeed);
    let _ended = call(&mut again, &sent);
    assert!(!again.calls.is_empty(), "it may be sent again once ended");
}
