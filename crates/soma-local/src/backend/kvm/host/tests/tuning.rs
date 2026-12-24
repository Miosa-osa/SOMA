//! The per-launch tuning options on the launch message between a client and a machine host.

use super::{LaunchWire, LaunchWireWithoutWindowed, launch_wire};
use crate::backend::kvm::lifecycle::LaunchTuning;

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

/// The options are carried by the function the client writes its frame with and read by the one
/// the host builds its machine from, one at a time: an option either function left out would
/// reach the host unset, and one a predating host could read would be served without it.
#[test]
fn each_tuning_option_reaches_the_host_by_itself_and_a_host_that_predates_it_refuses() {
    let unset = LaunchTuning::default();
    let options = [
        (
            "ephemeral_writeback",
            LaunchTuning {
                ephemeral_writeback: true,
                ..unset
            },
        ),
        (
            "huge_pages",
            LaunchTuning {
                huge_pages: true,
                ..unset
            },
        ),
        (
            "dedicated_cpu",
            LaunchTuning {
                dedicated_cpu: true,
                ..unset
            },
        ),
        (
            "eco_cpu",
            LaunchTuning {
                eco_cpu: true,
                ..unset
            },
        ),
        (
            "keep_alive",
            LaunchTuning {
                keep_alive: true,
                ..unset
            },
        ),
    ];
    for (name, tuning) in options {
        let mut frame = launch_wire(false);
        frame.carry(tuning);
        let written = serde_json::to_string(&frame).expect("encodes");
        let read: LaunchWire = serde_json::from_str(&written).expect("decodes");
        assert_eq!(read.tuning(), tuning, "{name} did not reach the host");
        assert!(
            serde_json::from_str::<LaunchWireWithoutWindowed>(&written).is_err(),
            "a host that predates {name} must refuse a launch that asks for it"
        );
    }
    let mut plain = launch_wire(false);
    plain.carry(unset);
    assert_eq!(plain.tuning(), unset);
    let written = serde_json::to_string(&plain).expect("encodes");
    assert!(serde_json::from_str::<LaunchWireWithoutWindowed>(&written).is_ok());
}
