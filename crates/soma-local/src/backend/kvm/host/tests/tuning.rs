//! The per-launch tuning options on the launch message between a client and a machine host.

use super::{LaunchWire, LaunchWireWithoutWindowed, launch_wire};

#[test]
fn an_eco_launch_crosses_with_its_tier_and_a_host_that_predates_it_refuses() {
    let shared = serde_json::to_value(launch_wire(false)).expect("encodes");
    assert!(shared.get("eco_cpu").is_none(), "{shared}");

    let mut eco = launch_wire(false);
    eco.eco_cpu = true;
    let written = serde_json::to_string(&eco).expect("encodes");
    let read: LaunchWire = serde_json::from_str(&written).expect("decodes");
    assert!(
        read.eco_cpu && !read.dedicated_cpu,
        "a host that strips the field would run the machine at the shared weight"
    );
    // The frame differs from a shared launch by this one member, and a host that does not know
    // the member refuses it instead of launching at the shared weight.
    assert!(serde_json::from_str::<LaunchWireWithoutWindowed>(&written).is_err());
}

#[test]
fn every_tuning_option_crosses_and_a_host_that_predates_them_refuses() {
    let mut tuned = launch_wire(false);
    tuned.ephemeral_writeback = true;
    tuned.huge_pages = true;
    tuned.dedicated_cpu = true;
    tuned.keep_alive = true;
    let encoded = serde_json::to_string(&tuned).expect("encodes tuned");
    assert!(serde_json::from_str::<LaunchWireWithoutWindowed>(&encoded).is_err());
    let decoded: LaunchWire = serde_json::from_str(&encoded).expect("decodes tuned");
    assert!(decoded.ephemeral_writeback && decoded.huge_pages && decoded.dedicated_cpu);
    assert!(decoded.keep_alive && !decoded.eco_cpu);
}
