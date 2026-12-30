//! A resume whose answer was lost, sent again (ADR 0118).

#[allow(
    dead_code,
    reason = "each integration test uses a subset of the shared fixtures"
)]
mod support;

use serde_json::{Value, json};
use support::{FakeFacade, Mode, as_tenant, call};

const OWNER: &str = "wl-desktop-proof";
const PATH: &str = "/v1/suspensions/0a1b2c3d4e5f60718293a4b5c6d7e8f9/resume";

fn resume(facade: &mut FakeFacade, tenant: &str, version: &str, body: &Value) -> (u16, Value) {
    let raw = as_tenant(tenant, "POST", PATH, &body.to_string());
    let stated = format!("soma-api-version: {version}\r\ncontent-type");
    call(facade, &raw.replacen("content-type", &stated, 1))
}

/// The host chose the sandbox's identity, so without its answer the caller had no name for a
/// sandbox that ran and was billed.
#[test]
fn the_same_resume_sent_again_names_the_sandbox_the_first_one_started() {
    let mut facade = FakeFacade::new(Mode::Succeed);
    facade.suspended_for = Some(OWNER);
    let same = json!({"operation_id": "c".repeat(32)});
    let (status, first) = resume(&mut facade, OWNER, "1.19", &same);
    assert_eq!(status, 201, "{first}");

    let (status, again) = resume(&mut facade, OWNER, "1.19", &same);
    assert_eq!(status, 201, "{again}");
    assert_eq!(again["result"], first["result"]);

    // Everyone and everything else reads what it did before, word for word.
    let (_, never) = resume(&mut facade, OWNER, "1.19", &json!({}));
    let another = json!({"operation_id": "c".repeat(32), "instance_id": "d".repeat(32)});
    for (tenant, version, body) in [
        ("wl-edge-other", "1.19", &same),
        (OWNER, "1.18", &same),
        (OWNER, "1.19", &json!({"operation_id": "e".repeat(32)})),
        (OWNER, "1.19", &another),
    ] {
        let (status, refused) = resume(&mut facade, tenant, version, body);
        assert_eq!(status, 404, "{tenant} {version} {body}: {refused}");
        assert_eq!(refused["error"]["code"], "suspension_not_found");
        assert_eq!(refused["error"]["message"], never["error"]["message"]);
    }
}

/// The first attempt was cut off before its answer, with the Suspension still there: a repeat that
/// named no sandbox was given a new identity, which the host refuses beside the one begun.
#[test]
fn a_repeat_takes_up_the_sandbox_its_first_attempt_was_launching() {
    let mut facade = FakeFacade::new(Mode::Succeed);
    facade.suspended_for = Some(OWNER);
    let begun = soma_local::EarlierResume {
        instance_id: soma::InstanceId::new("d".repeat(32)).expect("instance"),
        tenant: OWNER.to_owned(),
        receipt: None,
    };
    let operation = soma::OperationId::new("c".repeat(32)).expect("operation");
    facade.checkpoints.resumed = Some((operation, begun));
    let same = json!({"operation_id": "c".repeat(32)});
    let (status, body) = resume(&mut facade, OWNER, "1.19", &same);
    assert_eq!(status, 201, "{body}");
    assert_eq!(body["result"]["instance_id"], "d".repeat(32));
}
