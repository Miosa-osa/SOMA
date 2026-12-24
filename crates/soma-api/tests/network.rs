//! `network` on a create and the egress window routes of the loopback listener (ADR 0096).
//!
//! Before them a create that named a network was refused as an unknown field and every window
//! route answered 404, so a caller could neither ask for a windowed sandbox nor open one.

#[allow(
    dead_code,
    reason = "each integration test uses a subset of the shared fixtures"
)]
mod support;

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

/// A host that answers a deny and is still open has not closed the window, whatever its answer
/// was called: the caller is told, and the window stays this service's to close.
#[test]
fn a_close_the_host_answered_without_denying_is_not_a_close() {
    let id = instance('f');
    let mut facade = windowed(&id);
    let (status, _) = open(&mut facade, OWNER, &id, "call-1", 60_000);
    assert_eq!(status, 200);

    facade.egress.stuck = true;
    let (status, body) = close(&mut facade, &id, "call-1");
    assert_eq!(
        (status, &body["error"]["code"]),
        (502, &json!("egress_flip_failed"))
    );
    assert!(facade.egress.open, "the host is still open");

    // The window was not forgotten, so the same close is still this window's to make.
    facade.egress.stuck = false;
    let (status, body) = close(&mut facade, &id, "call-1");
    assert_eq!((status, &body["result"]["closed"]), (200, &json!(true)));
    assert!(!facade.egress.open);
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

/// An open does not wait on its facade for another change of the sandbox's egress: at a host that
/// does not answer, each open that waited would then have asked that host in its turn.
#[test]
fn an_open_sent_while_the_host_is_asked_for_another_is_told_to_ask_again() {
    let id = instance('5');
    let mut facade = windowed(&id);
    let (answer, answered) = std::sync::mpsc::channel();
    let second = id.clone();
    facade.egress.meanwhile = Some(Box::new(move || {
        std::thread::spawn(move || {
            let mut other = FakeFacade::new(Mode::Succeed);
            let refused = open(&mut other, "soma-platform", &second, "call-1", 60_000);
            let _ignored = answer.send((refused, other.egress.requests.len()));
        });
        let ((status, body), asked) = answered
            .recv_timeout(std::time::Duration::from_secs(20))
            .expect("the second open was answered while the first was in flight");
        assert_eq!(
            (status, &body["error"]["code"], &body["error"]["retryable"]),
            (409, &json!("egress_window_opening"), &json!(true))
        );
        assert_eq!(asked, 0, "the host was not asked for it");
    }));

    let (status, body) = open(&mut facade, OWNER, &id, "call-1", 60_000);
    assert_eq!(status, 200, "{body}");
}
