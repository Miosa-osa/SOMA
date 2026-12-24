//! The receipts the flow double answers with.

use serde_json::{Value, json};
use soma::{ExecutionReceipt, MachineShape};

use super::super::RECEIPT;
use crate::facade::LifecycleOutcome;

pub(super) fn lifecycle() -> LifecycleOutcome {
    outcome(serde_json::from_str(RECEIPT).expect("a document"))
}

/// The receipt of a machine of `shape` that was given its network, when it publishes ports, with
/// every address a receipt may name.
pub(super) fn launched(shape: Option<&MachineShape>) -> LifecycleOutcome {
    let Some(shape) = shape else {
        return lifecycle();
    };
    let network = shape.capabilities().network_policy();
    if network.published_ports().is_empty() {
        return lifecycle();
    }
    let mut receipt: Value = serde_json::from_str(RECEIPT).expect("a document");
    receipt["requested_shape"] = json!(shape);
    let ports: Vec<_> = network
        .published_ports()
        .iter()
        .map(|port| {
            json!({
                "bind": port.bind(), "host_port": port.host_port().requested(),
                "guest_port": port.guest_port(), "protocol": port.protocol(),
            })
        })
        .collect();
    let addresses: Vec<_> = (0..soma::MAX_ASSIGNED_ADDRESSES)
        .map(|n| json!({"address": format!("2001:db8:1111:1111:1111:1111:1111:{:x}", 0x1000 + n), "prefix_length": 128}))
        .collect();
    let given = &mut receipt["effective_network"];
    given["egress"]["value"] = json!(network.egress());
    given["dns"]["value"] = json!(network.dns());
    given["addresses"]["value"] = json!(addresses);
    given["published_ports"]["value"] = json!(ports);
    given["port_activation"]["value"] = json!("atomic_socket_handoff");
    outcome(receipt)
}

fn outcome(receipt: Value) -> LifecycleOutcome {
    let receipt: ExecutionReceipt = serde_json::from_value(receipt).expect("receipt");
    LifecycleOutcome {
        instance_id: receipt.instance_id().clone(),
        receipt,
    }
}
