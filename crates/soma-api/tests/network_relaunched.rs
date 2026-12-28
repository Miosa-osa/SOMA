//! What a create or a restore that replaced a lost machine does to a window of the old one (ADR 0096).

#[allow(
    dead_code,
    reason = "each integration test uses a subset of the shared fixtures"
)]
mod support;

use serde_json::{Value, json};
use soma_local::EgressSetRequest;
use support::{FakeFacade, Mode, as_tenant, call, egress::receipt_of};

const OWNER: &str = "wl-agent-run";
const OPEN: EgressSetRequest = EgressSetRequest {
    open: true,
    dns: true,
};
const CLOSED: EgressSetRequest = EgressSetRequest {
    open: false,
    dns: false,
};

fn launch(facade: &mut FakeFacade, id: &str, operation: &str) {
    let operation = soma::OperationId::new(operation.repeat(32)).expect("an operation");
    facade.egress.launch_receipt = Some(receipt_of(&operation));
    let body = json!({
        "image": "node:22",
        "instance_id": id,
        "operation_id": operation.as_str(),
        "network": {"egress": "denied", "windowed": true},
    });
    let request = as_tenant(OWNER, "POST", "/v1/sandboxes", &body.to_string());
    assert_eq!(call(facade, &request).0, 201);
}

/// Opens the window `call-1` for its longest time, and answers the status and `changed`.
fn open(facade: &mut FakeFacade, id: &str) -> (u16, Value) {
    let body = json!({"egress": "internet", "ttl_ms": 900_000, "window_id": "call-1"});
    let path = format!("/v1/sandboxes/{id}/network/egress");
    let (status, body) = call(facade, &as_tenant(OWNER, "POST", &path, &body.to_string()));
    (status, body["result"]["changed"].clone())
}

/// A window of the machine that is gone is not answered as open on the one that replaced it: the
/// host is asked to deny and then to open.
#[test]
fn a_window_of_a_lost_machine_is_not_open_on_the_one_that_replaced_it() {
    let id = "6".repeat(32);
    let mut facade = FakeFacade::new(Mode::Succeed);
    launch(&mut facade, &id, "a");
    assert_eq!(open(&mut facade, &id), (200, json!(true)));

    // The same create again is a replay: the window is still open and the host is not asked.
    launch(&mut facade, &id, "a");
    assert_eq!(open(&mut facade, &id), (200, json!(false)));
    assert_eq!(facade.egress.requests, vec![OPEN]);

    launch(&mut facade, &id, "b");
    facade.egress.open = false;
    assert_eq!(open(&mut facade, &id), (200, json!(true)));
    assert_eq!(facade.egress.requests, vec![OPEN, CLOSED, OPEN]);
}

/// The network a sandbox shows, as its status route answers it.
fn shown(facade: &mut FakeFacade, id: &str) -> Value {
    let path = format!("/v1/sandboxes/{id}/network");
    call(facade, &as_tenant(OWNER, "GET", &path, "")).1["result"].clone()
}

/// The restored machine is denied, whatever window the one before it had when it was lost.
#[test]
fn a_window_of_a_lost_machine_is_not_open_on_the_restored_one() {
    let id = "7".repeat(32);
    let mut facade = FakeFacade::new(Mode::Succeed);
    facade.checkpoints.recorded_shape =
        Some(soma::MachineShape::new(2, 2_048, 8_192).expect("shape"));
    let restore = |facade: &mut FakeFacade, operation: &str| {
        let body = json!({
            "operation_id": operation.repeat(32),
            "checkpoint_id": "e".repeat(32),
            "image": "node:22",
        });
        let path = format!("/v1/sandboxes/{id}/restore");
        let request = as_tenant("soma-platform", "POST", &path, &body.to_string());
        let (status, body) = call(facade, &request);
        assert_eq!(status, 200, "{body}");
    };
    launch(&mut facade, &id, "a");
    assert_eq!(open(&mut facade, &id), (200, json!(true)));

    restore(&mut facade, "b");
    facade.egress.open = false;
    assert_eq!(shown(&mut facade, &id)["base"], Value::Null);
    assert_eq!(open(&mut facade, &id), (200, json!(true)));
    assert_eq!(facade.egress.requests, vec![OPEN, CLOSED, OPEN]);

    // The same restore again is a replay, and the window opened since stays.
    restore(&mut facade, "b");
    assert_eq!(open(&mut facade, &id), (200, json!(false)));
    assert_eq!(shown(&mut facade, &id)["window_id"], "call-1");
}
