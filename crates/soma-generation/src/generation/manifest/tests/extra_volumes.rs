//! Optional group 18 (extra dynamic data-volume slots `1..=4`) and backward-compatibility pins.

use super::super::{
    MAX_EXTRA_VOLUME_SLOTS, PersistenceBinding, STEP_A_PERSISTENCE_PATHS, decode_manifest,
    encode_manifest, fixture,
};
use crate::generation::contracts;

#[test]
fn policy_four_with_zero_extra_volumes_emits_no_group_18_and_no_extra_slot_lines() {
    let manifest = fixture::profile_v4();
    assert_eq!(manifest.extra_volume_slots, 0);
    assert_eq!(manifest.device_set().extra_volumes(), 0);
    let bytes = encode_manifest(&manifest).expect("encodes");
    // Group 17 ends with the final persistence path bytes; no group 18 follows when slots == 0.
    let last_path = STEP_A_PERSISTENCE_PATHS.last().expect("path").as_bytes();
    assert!(
        bytes.ends_with(last_path),
        "policy 4 manifest with 0 extra slots must end immediately after group 17"
    );
    let line = String::from_utf8(manifest.command_line.clone()).expect("utf8");
    assert!(!line.contains("soma.extra_volumes="));
    assert!(!line.contains("0xd0007000"));
    let contract =
        String::from_utf8(contracts::device_contract_statement(manifest.device_set())).unwrap();
    assert!(contract.contains("slot6 mmio=0xd0006000"));
    assert!(!contract.contains("slot7"));
    assert!(!contract.contains("extra-volume-"));
    assert_eq!(decode_manifest(&bytes).expect("decodes"), manifest);
}

#[test]
fn group_18_round_trips_for_one_through_four_slots_on_live_resize_and_fixed_memory_policies() {
    for slots in 1..=MAX_EXTRA_VOLUME_SLOTS {
        // Policy 4 (live-resize v3 machine contract).
        let mut v4 = fixture::profile_v4();
        v4.extra_volume_slots = slots;
        let devices = v4.device_set();
        assert_eq!(devices.extra_volumes(), slots);
        assert!(devices.volume());
        v4.command_line = contracts::kernel_command_line_for(devices, 3).expect("v3 line");
        v4.device_contract = contracts::device_contract_v1(devices);
        let bytes = encode_manifest(&v4).expect("encodes v4 with group 18");
        assert_eq!(&bytes[bytes.len() - 2..], &[18, slots]);
        let decoded = decode_manifest(&bytes).expect("decodes v4 with group 18");
        assert_eq!(decoded, v4);
        assert_eq!(decoded.extra_volume_slots, slots);
        assert_eq!(decoded.device_set().extra_volumes(), slots);

        let line = String::from_utf8(decoded.command_line.clone()).expect("utf8");
        assert!(line.ends_with(&format!("soma.volume=/dev/vdc soma.extra_volumes={slots}")));
        let contract =
            String::from_utf8(contracts::device_contract_statement(decoded.device_set())).unwrap();
        for idx in 0..slots {
            assert!(contract.contains(&format!("slot{} ", 7 + idx)));
            assert!(contract.contains(&format!("role=extra-volume-{idx}")));
        }

        // Policy 9 (fixed-memory v7 machine contract with persistence enabled).
        let mut v9 = fixture::profile_v4();
        v9.compiler_policy_version = 9;
        v9.machine_contract = contracts::machine_contract_for(7).expect("v7 contract");
        v9.shape.hotplug_bytes = 0;
        v9.extra_volume_slots = slots;
        let v9_devices = v9.device_set();
        assert!(!v9_devices.mem());
        assert_eq!(v9_devices.extra_volumes(), slots);
        v9.command_line = contracts::kernel_command_line_for(v9_devices, 7).expect("v7 line");
        v9.device_contract = contracts::device_contract_v1(v9_devices);
        let v9_bytes = encode_manifest(&v9).expect("encodes v9 with group 18");
        assert_eq!(decode_manifest(&v9_bytes).expect("decodes v9"), v9);
    }
}

#[test]
fn hostile_and_invalid_group_18_encodings_are_refused() {
    // Reject > 4 slots at encode.
    let mut too_many = fixture::profile_v4();
    too_many.extra_volume_slots = MAX_EXTRA_VOLUME_SLOTS + 1;
    assert!(encode_manifest(&too_many).is_err());

    // Reject extra slots when persistence is disabled.
    let mut no_persistence = fixture::profile_v4();
    no_persistence.persistence = PersistenceBinding::default();
    no_persistence.extra_volume_slots = 1;
    assert!(encode_manifest(&no_persistence).is_err());

    // Reject extra slots below policy 4.
    let mut too_old = fixture::profile_v3();
    too_old.extra_volume_slots = 1;
    assert!(encode_manifest(&too_old).is_err());

    // Reject hostile wire payloads appended to a valid policy-4 manifest.
    let base = encode_manifest(&fixture::profile_v4()).expect("encodes base");
    for suffix in [
        vec![18],       // truncated group 18
        vec![18, 0],    // non-canonical zero count
        vec![18, 5],    // count above MAX_EXTRA_VOLUME_SLOTS
        vec![19, 1],    // unknown group tag
        vec![18, 4, 0], // trailing garbage after group 18
    ] {
        let mut wire = base.clone();
        wire.extend_from_slice(&suffix);
        assert!(
            decode_manifest(&wire).is_err(),
            "suffix {suffix:?} must be refused"
        );
    }

    // Reject group 18 on a wire manifest whose persistence group has enabled=false.
    let mut disabled = fixture::profile_v4();
    disabled.persistence = PersistenceBinding::default();
    let mut disabled_wire = encode_manifest(&disabled).expect("encodes disabled");
    disabled_wire.extend_from_slice(&[18, 1]);
    assert!(decode_manifest(&disabled_wire).is_err());

    // Reject group 18 appended to a policy-3 manifest.
    let mut v3_wire = encode_manifest(&fixture::profile_v3()).expect("encodes v3");
    v3_wire.extend_from_slice(&[18, 1]);
    assert!(decode_manifest(&v3_wire).is_err());
}
