//! A `PATCH .../resources` that names its attempt, sent again while the first is being applied.

#[allow(
    dead_code,
    reason = "each integration test uses a subset of the shared fixtures"
)]
mod support;

use std::{sync::mpsc::channel, thread, time::Duration};

use support::{FIXTURE_INSTANCE_ID, FakeFacade, Mode, call, identified};

/// A host that does not answer holds the first attempt. The repeats are refused at once and do
/// not ask it: one that waited would hold a facade meanwhile, and then ask the host itself,
/// because an attempt that was not answered is not kept.
#[test]
fn a_repeat_of_an_attempt_in_flight_is_refused_at_once_and_applied_once_that_has_ended() {
    let path = format!("/v1/sandboxes/{FIXTURE_INSTANCE_ID}/resources");
    let resize = |id: &str| {
        let body = format!(r#"{{"cpu_count":2,"operation_id":"{id}"}}"#);
        identified("PATCH", &path, &body)
    };
    let attempt = resize(&"a".repeat(32));
    let others = [attempt.clone(), resize(&"b".repeat(32))];

    let mut first = FakeFacade::new(Mode::Succeed);
    first.resize_meanwhile = Some(Box::new(move || {
        for sent in others {
            let (answer, answered) = channel();
            thread::spawn(move || {
                let mut facade = FakeFacade::new(Mode::Succeed);
                let refused = call(&mut facade, &sent);
                let _ignored = answer.send((refused, facade.calls.len()));
            });
            let ((status, body), asked) = answered
                .recv_timeout(Duration::from_secs(20))
                .expect("a repeat is answered while the first is in flight");
            assert_eq!(status, 429, "{body}");
            assert_eq!(body["error"]["code"], "sandbox_busy");
            assert_eq!(body["error"]["retryable"], true);
            assert_eq!(asked, 0, "the host was not asked again");
        }
    }));
    // The double has no size to answer with, as a host that never answered.
    let (status, body) = call(&mut first, &attempt);
    assert_eq!(status, 503, "{body}");

    let mut again = FakeFacade::new(Mode::Succeed);
    let (status, _) = call(&mut again, &attempt);
    assert_eq!(status, 503);
    assert_eq!(again.calls.len(), 1, "the attempt may be tried again");
}
