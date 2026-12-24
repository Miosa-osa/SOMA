//! Wire compatibility for `keep_alive` launches. The idle watch is tested beside it.

use super::{LaunchWireWithoutWindowed, launch_wire_with};
use crate::backend::kvm::host::wire::LaunchWire;

#[test]
fn ordinary_launch_omits_keep_alive_so_older_hosts_still_decode_it() {
    let ordinary = launch_wire_with(false, false);
    let value = serde_json::to_value(&ordinary).expect("encodes");
    assert!(value.get("keep_alive").is_none(), "{value}");

    let text = serde_json::to_string(&ordinary).expect("encodes");
    assert!(
        serde_json::from_str::<LaunchWireWithoutWindowed>(&text).is_ok(),
        "older hosts must decode launches with keep_alive disabled"
    );

    let decoded: LaunchWire = serde_json::from_str(&text).expect("decodes");
    assert!(!decoded.keep_alive);
}

#[test]
fn keep_alive_launch_encodes_field_and_fails_closed_on_older_hosts() {
    let mut keep_alive = launch_wire_with(false, false);
    keep_alive.keep_alive = true;

    let value = serde_json::to_value(&keep_alive).expect("encodes");
    assert_eq!(value.get("keep_alive"), Some(&serde_json::json!(true)));

    let text = serde_json::to_string(&keep_alive).expect("encodes");
    assert!(
        serde_json::from_str::<LaunchWireWithoutWindowed>(&text).is_err(),
        "older hosts without keep_alive support must fail closed instead of silently killing after 30m"
    );

    let decoded: LaunchWire = serde_json::from_str(&text).expect("decodes");
    assert!(decoded.keep_alive);
}
