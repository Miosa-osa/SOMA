//! `network` on a create and the egress window routes of the loopback listener (ADR 0096).
//!
//! Before them a create that named a network was refused as an unknown field and every window
//! route answered 404, so a caller could neither ask for a windowed sandbox nor open one.

#[allow(
    dead_code,
    reason = "each integration test uses a subset of the shared fixtures"
)]
mod support;

use std::{
    sync::{Mutex, PoisonError},
    time::{Duration, Instant},
};

use serde_json::{Value, json};
use soma::InstanceId;
use soma_local::{EgressSetFailure, EgressSetRequest};
use support::{Call, FakeFacade, Mode, as_tenant, call};

const OWNER: &str = "wl-agent-run";
const OTHER: &str = "wl-edge-other";
const OPEN: EgressSetRequest = EgressSetRequest {
    open: true,
    dns: true,
};
const CLOSED: EgressSetRequest = EgressSetRequest {
    open: false,
    dns: false,
};

/// Held by a test that leaves a window due or closes the due ones: the table is the process's,
/// and a sweep closes whatever is due on the host of the test that runs it.
static SWEEP: Mutex<()> = Mutex::new(());

/// The window table is the process's, so every test names a sandbox of its own.
fn instance(tag: char) -> String {
    tag.to_string().repeat(32)
}

fn create(facade: &mut FakeFacade, id: &str, network: &Value) -> (u16, Value) {
    let body = json!({"image": "node:22", "instance_id": id, "network": network});
    call(
        facade,
        &as_tenant(OWNER, "POST", "/v1/sandboxes", &body.to_string()),
    )
}

/// A facade holding one sandbox its owner created denied and windowed.
fn windowed(id: &str) -> FakeFacade {
    let mut facade = FakeFacade::new(Mode::Succeed);
    let (status, _) = create(
        &mut facade,
        id,
        &json!({"egress": "denied", "windowed": true}),
    );
    assert_eq!(status, 201, "the windowed create is served");
    facade
}

fn open(
    facade: &mut FakeFacade,
    tenant: &str,
    id: &str,
    window: &str,
    ttl_ms: u64,
) -> (u16, Value) {
    let body = json!({"egress": "internet", "ttl_ms": ttl_ms, "window_id": window});
    let path = format!("/v1/sandboxes/{id}/network/egress");
    call(facade, &as_tenant(tenant, "POST", &path, &body.to_string()))
}

fn close(facade: &mut FakeFacade, id: &str, window: &str) -> (u16, Value) {
    let path = format!("/v1/sandboxes/{id}/network/egress/{window}");
    call(facade, &as_tenant(OWNER, "DELETE", &path, ""))
}

fn network(facade: &mut FakeFacade, id: &str) -> Value {
    let path = format!("/v1/sandboxes/{id}/network");
    let (status, body) = call(facade, &as_tenant(OWNER, "GET", &path, ""));
    assert_eq!(status, 200);
    body["result"].clone()
}

#[test]
fn a_create_states_back_the_network_it_named_and_launches_it() {
    let id = instance('a');
    let mut facade = FakeFacade::new(Mode::Succeed);
    let (status, body) = create(
        &mut facade,
        &id,
        &json!({"egress": "denied", "windowed": true}),
    );
    assert_eq!(status, 201, "{body}");
    assert_eq!(
        body["result"]["network"],
        json!({"egress": "denied", "windowed": true})
    );
    assert!(facade.egress.windowed, "the launch asked for a window");
    assert_eq!(
        network(&mut facade, &id)["base"],
        json!({"egress": "denied", "windowed": true})
    );

    let (status, body) = create(&mut facade, &instance('b'), &json!({"egress": "internet"}));
    assert_eq!(status, 201, "{body}");
    assert_eq!(body["result"]["network"], json!({"egress": "internet"}));
    assert!(!facade.egress.windowed);

    // Neither a misspelling nor a window beside an open network is served as something else.
    for refused in [
        json!({"egress": "internet", "windowed": true}),
        json!({"egress": "public"}),
        json!({"egress": "denied", "window": true}),
    ] {
        facade.calls.clear();
        let (status, _) = create(&mut facade, &instance('c'), &refused);
        assert_eq!(status, 400, "{refused}");
        assert!(!facade.calls.contains(&Call::Launch), "{refused}");
    }
}

#[test]
fn a_window_is_open_once_the_host_confirmed_it_and_closes_by_its_own_id() {
    let id = instance('d');
    let mut facade = windowed(&id);

    let (status, body) = open(&mut facade, OWNER, &id, "call-1", 60_000);
    assert_eq!(status, 200, "{body}");
    let opened = &body["result"];
    assert_eq!(body["operation"], "sandbox.network.egress.open");
    assert_eq!(opened["window_id"], "call-1");
    assert_eq!(opened["egress"], "internet");
    assert_eq!(opened["changed"], true);
    assert!(opened["expires_at"].is_string());
    assert_eq!(facade.egress.requests, vec![OPEN]);
    let read = network(&mut facade, &id);
    assert_eq!(read["current"], json!({"egress": "internet", "dns": true}));
    assert_eq!(read["window_id"], "call-1");

    // The same id is the same window: nothing is asked of the host again.
    let (status, body) = open(&mut facade, OWNER, &id, "call-1", 900_000);
    assert_eq!((status, &body["result"]["changed"]), (200, &json!(false)));
    assert_eq!(facade.egress.requests.len(), 1);
    // A second window, and a close under another id, are refused without touching the first.
    let (status, body) = open(&mut facade, OWNER, &id, "call-2", 60_000);
    assert_eq!(
        (status, &body["error"]["code"]),
        (409, &json!("egress_window_open"))
    );
    let (status, body) = close(&mut facade, &id, "call-2");
    assert_eq!(
        (status, &body["error"]["code"]),
        (409, &json!("egress_window_mismatch"))
    );
    assert!(facade.egress.open);

    let (status, body) = close(&mut facade, &id, "call-1");
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        body["result"],
        json!({"instance_id": id, "window_id": "call-1", "egress": "denied", "closed": true, "changed": true})
    );
    assert!(!facade.egress.open);
    let read = network(&mut facade, &id);
    assert_eq!(read["current"], json!({"egress": "denied", "dns": false}));
    assert_eq!(read["window_id"], Value::Null);
}

#[test]
fn an_open_the_host_did_not_confirm_leaves_the_sandbox_denied() {
    let id = instance('e');
    let mut facade = windowed(&id);
    facade
        .egress
        .failures
        .push_back(EgressSetFailure::FlipFailed);

    let (status, body) = open(&mut facade, OWNER, &id, "call-1", 60_000);
    assert_eq!(
        (status, &body["error"]["code"]),
        (502, &json!("egress_flip_failed"))
    );
    // It was closed again before the caller was told, and no window is left recorded.
    assert_eq!(facade.egress.requests, vec![OPEN, CLOSED]);
    assert_eq!(network(&mut facade, &id)["window_id"], Value::Null);
    let (status, _) = open(&mut facade, OWNER, &id, "call-2", 60_000);
    assert_eq!(
        status, 200,
        "a later window is not blocked by the failed one"
    );
}

#[test]
fn a_window_that_ran_out_is_closed_without_its_caller() {
    let _sweep = SWEEP.lock().unwrap_or_else(PoisonError::into_inner);
    let id = instance('f');
    let mut facade = windowed(&id);
    let (status, _) = open(&mut facade, OWNER, &id, "call-1", 1);
    assert_eq!(status, 200);
    let later = Instant::now() + Duration::from_secs(1);

    // A close the host does not confirm is reported and stays due.
    facade
        .egress
        .failures
        .push_back(EgressSetFailure::Unavailable);
    let unconfirmed = soma_api::egress::close_expired(&mut facade, later);
    assert_eq!(unconfirmed, vec![InstanceId::new(&id).expect("an id")]);
    assert!(facade.egress.open);

    assert!(soma_api::egress::close_expired(&mut facade, later).is_empty());
    assert!(!facade.egress.open, "the sweep closed the window");
    assert_eq!(network(&mut facade, &id)["window_id"], Value::Null);
    facade.egress.requests.clear();
    assert!(soma_api::egress::close_expired(&mut facade, later).is_empty());
    assert!(
        facade.egress.requests.is_empty(),
        "a closed window is not closed again"
    );
}

#[test]
fn only_the_owner_of_a_windowed_sandbox_opens_its_egress() {
    let id = instance('1');
    let mut facade = windowed(&id);
    let (status, _) = open(&mut facade, OTHER, &id, "call-1", 60_000);
    assert_eq!(status, 404, "another tenant reads the sandbox as absent");
    assert!(facade.egress.requests.is_empty());

    // A sandbox created with a network that holds no bundle has nothing to open.
    let plain = instance('2');
    let (status, _) = create(&mut facade, &plain, &json!({"egress": "denied"}));
    assert_eq!(status, 201);
    let (status, body) = open(&mut facade, OWNER, &plain, "call-1", 60_000);
    assert_eq!(
        (status, &body["error"]["code"]),
        (409, &json!("egress_not_windowed"))
    );
    assert_eq!(network(&mut facade, &plain)["window_id"], Value::Null);

    for (window, ttl_ms) in [("call 1", 60_000), ("call-1", 0), ("call-1", 900_001)] {
        let (status, _) = open(&mut facade, OWNER, &plain, window, ttl_ms);
        assert_eq!(status, 400, "{window} {ttl_ms}");
    }
}

/// The record can go while the host is asked, as when the sandbox is forgotten. The host then
/// holds an open window that nothing would close, and the caller is told the open failed.
#[test]
fn an_open_whose_record_went_while_the_host_was_asked_is_denied_again() {
    let id = instance('4');
    let mut facade = windowed(&id);
    let forgotten = InstanceId::new(&id).expect("an id");
    facade.egress.meanwhile = Some(Box::new(move || soma_api::egress::forget(&forgotten)));

    let (status, body) = open(&mut facade, OWNER, &id, "call-1", 60_000);
    assert_eq!(
        (status, &body["error"]["code"]),
        (502, &json!("egress_flip_failed"))
    );
    assert_eq!(facade.egress.requests, vec![OPEN, CLOSED]);
    assert!(!facade.egress.open, "the host was left denied");
}

/// A restart loses every timer, so the first thing the service does is ask each sandbox to deny.
/// A sandbox that does not answer is still owed the deny, and the sweep keeps asking.
#[test]
fn a_restart_closes_the_windows_the_previous_process_left_open() {
    let _sweep = SWEEP.lock().unwrap_or_else(PoisonError::into_inner);
    let id = InstanceId::new(instance('3')).expect("an id");
    let mut facade = FakeFacade::new(Mode::Succeed);
    facade.egress.windowed = true;
    facade.egress.open = true;
    facade
        .egress
        .failures
        .push_back(EgressSetFailure::Unavailable);

    let unconfirmed = soma_api::egress::recover(&mut facade, std::slice::from_ref(&id));
    assert_eq!(unconfirmed, vec![id.clone()]);
    assert!(facade.egress.open, "the host did not answer the first deny");

    assert!(soma_api::egress::close_expired(&mut facade, Instant::now()).is_empty());
    assert_eq!(facade.egress.requests, vec![CLOSED, CLOSED]);
    assert!(!facade.egress.open, "the sweep closed the window");
}
