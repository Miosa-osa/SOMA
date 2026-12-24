//! What a suspension does to the network the service has on record for its sandbox (ADR 0096).

#[allow(
    dead_code,
    reason = "each integration test uses a subset of the shared fixtures"
)]
mod support;

use serde_json::{Value, json};
use soma::InstanceId;
use soma_local::SuspensionFailure;
use support::{FakeFacade, Mode, as_tenant, call};

const OWNER: &str = "wl-agent-run";

/// Suspends a sandbox created with a network, and answers the status and the `base` on record
/// afterwards. The window table is the process's, so every test names a sandbox of its own.
fn suspended(
    id: &str,
    ends: impl FnOnce() -> Result<(), SuspensionFailure> + Send + 'static,
) -> (u16, Value) {
    let mut facade = FakeFacade::new(Mode::Succeed);
    facade.suspends = Some(Box::new(ends));
    let mut send =
        |method, path: &str, body: &str| call(&mut facade, &as_tenant(OWNER, method, path, body));
    let network = json!({"egress": "denied", "windowed": false});
    let create = json!({"image": "node:22", "instance_id": id, "network": network}).to_string();
    assert_eq!(send("POST", "/v1/sandboxes", &create).0, 201);
    let path = format!("/v1/sandboxes/{id}/network");
    assert_eq!(send("GET", &path, "").1["result"]["base"], network);

    let (status, _) = send("POST", &format!("/v1/sandboxes/{id}/suspend"), "{}");
    (status, send("GET", &path, "").1["result"]["base"].clone())
}

/// The window table kept what the suspended sandbox was created with, and a sandbox created after
/// it under the same identity was told that was its own.
#[test]
fn a_suspension_forgets_the_network_the_sandbox_was_created_with() {
    let (status, base) = suspended(&"6".repeat(32), || Ok(()));
    assert_eq!((status, base), (200, Value::Null));
}

/// The sandbox has ended although nothing could be sealed, as on a full disk. A store that refused
/// before anything was read leaves the sandbox running, and its network on record.
#[test]
fn only_a_failure_that_ended_the_sandbox_forgets_its_network() {
    let unsealed = || Err(SuspensionFailure::Unsealed("full".to_owned()));
    let (status, base) = suspended(&"7".repeat(32), unsealed);
    assert_eq!((status, base), (500, Value::Null));

    let refused = || Err(SuspensionFailure::Store("full".to_owned()));
    let (status, base) = suspended(&"8".repeat(32), refused);
    assert_eq!(status, 500);
    assert_eq!(base["egress"], "denied");
}

/// The host lets go of the identity before it seals, which takes as long as the memory is large. A
/// sandbox created under it meanwhile lost its network, and with it the timer of an open window.
#[test]
fn a_suspension_keeps_the_network_of_a_sandbox_created_while_it_was_sealed() {
    let id = "9".repeat(32);
    let instance = InstanceId::new(&id).expect("an id");
    let (status, base) = suspended(&id, move || {
        soma_api::egress::created(&instance, "denied", true);
        Ok(())
    });
    assert_eq!(status, 200);
    assert_eq!(base, json!({"egress": "denied", "windowed": true}));
}
