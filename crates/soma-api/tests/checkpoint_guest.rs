//! What a caller is told of the guest around a capture, and what it may ask of it (ADR 0121).

#[allow(
    dead_code,
    reason = "each integration test uses a subset of the shared fixtures"
)]
mod support;

use support::{FIXTURE_INSTANCE_ID, FakeFacade, Mode, call, identified, stating};

const CHECKPOINT: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

/// A caller that states no version, or one before the note, is answered the receipt it always
/// was, member for member, unless it asked the guest to write its files.
#[test]
fn what_the_guest_did_is_told_to_a_caller_that_knows_it_or_asked_for_it() {
    let path = format!("/v1/sandboxes/{FIXTURE_INSTANCE_ID}/checkpoints");
    let mut facade = FakeFacade::new(Mode::Succeed);
    facade.checkpoints.publish(CHECKPOINT);
    let plain = format!(r#"{{"operation_id":"{CHECKPOINT}"}}"#);
    let flushing = format!(r#"{{"operation_id":"{CHECKPOINT}","flush_timeout_ms":30000}}"#);
    let guest = serde_json::json!({"programs": "frozen", "stopped_ms": 41, "flush": "written"});

    for (request, told) in [
        (identified("POST", &path, &plain), false),
        (stating("1.18", "POST", &path, &plain), false),
        (stating("1.19", "POST", &path, &plain), true),
        (identified("POST", &path, &flushing), true),
    ] {
        let (status, answer) = call(&mut facade, &request);
        assert_eq!(status, 200, "{answer}");
        assert_eq!(answer["result"]["checkpoint_id"], CHECKPOINT);
        let expected = told.then_some(&guest);
        assert_eq!(answer["result"].get("guest"), expected, "{request}");
    }
    assert_eq!(facade.checkpoints.flushes, [None, None, None, Some(30_000)]);

    for (version, told) in [("1.18", false), ("1.19", true)] {
        let (_, answer) = call(&mut facade, &stating(version, "GET", &path, ""));
        let listed = &answer["result"]["checkpoints"][0];
        assert_eq!(listed.get("guest"), told.then_some(&guest), "{version}");
    }
    for refused in ["0", "300001", "-1", "\"1\""] {
        let body = format!(r#"{{"operation_id":"{CHECKPOINT}","flush_timeout_ms":{refused}}}"#);
        assert_eq!(call(&mut facade, &identified("POST", &path, &body)).0, 400);
    }
    assert_eq!(facade.checkpoints.flushes.len(), 4, "none reached the host");
}
