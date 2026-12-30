//! What a tenant asked to keep on this host: the limits a capture is held to, and the listing.

#[allow(
    dead_code,
    reason = "each integration test uses a subset of the shared fixtures"
)]
mod support;

use soma_api::owners::Resource;
use support::{FIXTURE_INSTANCE_ID, FakeFacade, Mode, as_tenant, call, identified};

const OPERATION: &str = "99999999999999999999999999999999";
const CHECKPOINT: &str = "77777777777777777777777777777777";
const OWNER: &str = "tenant-a";

fn kept_by_owner() -> FakeFacade {
    let mut facade = FakeFacade::new(Mode::Succeed);
    facade
        .owners
        .claim(Resource::Sandbox, FIXTURE_INSTANCE_ID, OWNER)
        .expect("claim");
    facade.checkpoints.publish(CHECKPOINT);
    facade
}

#[test]
fn only_a_capture_said_to_be_the_tenants_is_held_to_its_limits() {
    let path = format!("/v1/sandboxes/{FIXTURE_INSTANCE_ID}/checkpoints");
    let mut facade = kept_by_owner();
    let mut capture = |request: &str| {
        let body = format!(r#"{{"operation_id":"{OPERATION}"{request}}}"#);
        call(&mut facade, &as_tenant(OWNER, "POST", &path, &body))
    };

    let (status, answer) = capture(r#","tenant_request":{"max_count":1}"#);
    assert_eq!(status, 403, "{answer}");
    assert_eq!(answer["error"]["code"], "checkpoint_count_exceeded");
    assert_eq!(answer["error"]["retryable"], false);

    let (status, answer) = capture(r#","tenant_request":{"max_count":2}"#);
    assert_eq!(status, 200, "{answer}");
    let (status, _) = capture(r#","tenant_request":{}"#);
    assert_eq!(status, 200, "no limit was sent");
    // The double captures nothing for the platform itself, which shows which way this went.
    let (_, answer) = capture("");
    assert_eq!(answer["error"]["code"], "checkpoint_unsupported");
}

/// The runner decides who owns its sandboxes and leaves no owner record.
#[test]
fn the_platform_cannot_ask_for_a_tenant_this_host_does_not_know() {
    let mut facade = FakeFacade::new(Mode::Succeed);
    facade.checkpoints.publish(CHECKPOINT);
    let path = format!("/v1/sandboxes/{FIXTURE_INSTANCE_ID}/checkpoints");
    let body = format!(r#"{{"operation_id":"{OPERATION}","tenant_request":{{"max_count":2}}}}"#);

    let (status, answer) = call(&mut facade, &identified("POST", &path, &body));
    assert_eq!(status, 409, "{answer}");
    assert_eq!(answer["error"]["code"], "checkpoint_tenant_unknown");
    assert_eq!(answer["error"]["retryable"], false);
    assert!(facade.checkpoints.tenant.lock().expect("tenant").is_none());

    let owners = &facade.owners;
    owners
        .claim(Resource::Sandbox, FIXTURE_INSTANCE_ID, OWNER)
        .expect("claim");
    let (status, answer) = call(&mut facade, &identified("POST", &path, &body));
    assert_eq!(status, 200, "{answer}");
    let tenant = facade.checkpoints.tenant.lock().expect("tenant").clone();
    assert_eq!(tenant.as_deref(), Some(OWNER));
}

#[test]
fn a_tenant_lists_what_it_keeps_and_the_platform_what_everyone_does() {
    let mut facade = kept_by_owner();
    let mut list = |request: &str| {
        let (status, answer) = call(&mut facade, request);
        assert_eq!(status, 200, "{answer}");
        answer["result"].clone()
    };
    let path = "/v1/checkpoints";

    let mine = list(&as_tenant(OWNER, "GET", path, ""));
    assert_eq!(mine["count"], 1);
    assert_eq!(mine["disk_bytes"], 8_192);
    let entry = &mine["checkpoints"][0];
    assert_eq!(entry["checkpoint"]["checkpoint_id"], CHECKPOINT);
    assert_eq!(entry["disk_bytes"], 8_192);
    assert_eq!(entry["tenant"], OWNER);
    assert_eq!(entry["tenant_requested"], true);

    assert_eq!(list(&as_tenant("tenant-b", "GET", path, ""))["count"], 0);
    assert_eq!(list(&identified("GET", path, ""))["count"], 1);
}

#[test]
fn a_facade_that_keeps_no_account_says_so_instead_of_listing_nothing() {
    let mut facade = kept_by_owner();
    facade.checkpoints.unlisted = true;
    let (status, answer) = call(&mut facade, &as_tenant(OWNER, "GET", "/v1/checkpoints", ""));
    assert_eq!(status, 409, "{answer}");
    assert_eq!(answer["error"]["code"], "checkpoint_unsupported");
}
