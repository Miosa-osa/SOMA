//! Wire compatibility for `cpu_tier` across the parent-to-machine-host handoff channel.

use soma::CpuTier;

use super::{LaunchWireWithoutWindowed, launch_wire_with};
use crate::backend::kvm::host::wire::LaunchWire;

#[test]
fn shared_cpu_tier_is_omitted_from_launch_wire_for_older_host_compatibility() {
    let ordinary = launch_wire_with(false, false);
    let value = serde_json::to_value(&ordinary).expect("encodes");
    assert!(value.get("cpu_tier").is_none(), "{value}");
    let encoded = serde_json::to_string(&ordinary).expect("encodes");
    assert!(serde_json::from_str::<LaunchWireWithoutWindowed>(&encoded).is_ok());
}

#[test]
fn eco_cpu_tier_crosses_launch_wire_and_older_hosts_fail_closed() {
    let mut eco = launch_wire_with(false, false);
    eco.cpu_tier = CpuTier::Eco;
    let encoded = serde_json::to_string(&eco).expect("encodes eco");
    assert!(
        encoded.contains("\"cpu_tier\":\"eco\""),
        "eco tier must be serialized explicitly: {encoded}"
    );
    assert!(
        serde_json::from_str::<LaunchWireWithoutWindowed>(&encoded).is_err(),
        "an older host that does not know eco must refuse rather than run with default weight"
    );
    let decoded: LaunchWire = serde_json::from_str(&encoded).expect("decodes eco");
    assert_eq!(decoded.cpu_tier, CpuTier::Eco);
}
