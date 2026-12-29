//! A suspension says that the sandbox had lost writes (ADR 0118).

#[allow(
    dead_code,
    reason = "each integration test uses a subset of the shared fixtures"
)]
mod support;

use support::{FIXTURE_INSTANCE_ID, FakeFacade, Mode, call, stating};

#[test]
fn the_answer_of_a_suspension_says_that_writes_were_lost_and_still_succeeds() {
    let lost = |version| {
        let mut facade = FakeFacade::new(Mode::Succeed);
        // The double's suspension lost some.
        facade.suspends = Some(Box::new(|| Ok(())));
        let path = format!("/v1/sandboxes/{FIXTURE_INSTANCE_ID}/suspend");
        let (status, body) = call(&mut facade, &stating(version, "POST", &path, "{}"));
        assert_eq!(status, 200, "{body}");
        body["result"].get("writes_lost").cloned()
    };
    assert_eq!(lost("1.19"), Some(true.into()));
    assert_eq!(lost("1.18"), None);
}
