use super::*;

#[test]
fn versions_round_trip_and_refuse_unknown_ones() {
    for contract in MachineContract::ALL {
        assert_eq!(
            MachineContract::from_version(contract.version()),
            Some(contract)
        );
    }
    assert_eq!(MachineContract::from_version(0), None);
    assert_eq!(MachineContract::from_version(8), None);
    assert_eq!(
        MachineContract::require(9),
        Err(UnknownContractVersion { version: 9 })
    );
}

#[test]
fn version_two_admits_more_than_version_one_and_drops_noapic() {
    assert_eq!(MachineContract::V1.max_vcpus(), 1);
    assert_eq!(MachineContract::V2.max_vcpus(), 8);
    assert_eq!(
        MachineContract::V1.max_memory_bytes(),
        3 * 1024 * 1024 * 1024
    );
    assert_eq!(
        MachineContract::V2.max_memory_bytes(),
        16 * 1024 * 1024 * 1024
    );
    assert!(MachineContract::V1.base_arguments().contains(&"noapic"));
    assert!(!MachineContract::V2.base_arguments().contains(&"noapic"));
    assert!(!MachineContract::V1.writes_mp_table());
    assert!(MachineContract::V2.writes_mp_table());
}

#[test]
fn version_three_is_version_two_plus_the_memory_device() {
    let v3 = MachineContract::V3;
    assert_eq!(v3.version(), 3);
    assert_eq!(v3.max_vcpus(), MachineContract::V2.max_vcpus());
    assert_eq!(
        v3.max_memory_bytes(),
        MachineContract::V2.max_memory_bytes()
    );
    assert!(v3.writes_mp_table() && v3.has_memory_device());
    assert!(!MachineContract::V2.has_memory_device());
    // The memory device is declared by the device set, not by a contract argument, so the
    // fixed arguments are version 2's exactly.
    assert_eq!(v3.base_arguments(), MachineContract::V2.base_arguments());
}

#[test]
fn version_seven_enables_network_offloads_while_older_contracts_stay_legacy() {
    for contract in MachineContract::ALL {
        assert_eq!(contract.has_net_offloads(), contract == MachineContract::V7);
    }
    assert_eq!(MachineContract::V7.version(), 7);
    assert_eq!(MachineContract::V7.max_vcpus(), V4_MAX_VCPUS);
    assert_eq!(MachineContract::V7.max_memory_bytes(), V5_MAX_MEMORY_BYTES);
    assert!(MachineContract::V7.writes_mp_table());
    assert!(!MachineContract::V7.has_memory_device());
}

#[test]
fn acceptance_bounds_are_inclusive_and_aligned() {
    let v2 = MachineContract::V2;
    assert!(v2.accepts_vcpus(1));
    assert!(v2.accepts_vcpus(8));
    assert!(!v2.accepts_vcpus(0));
    assert!(!v2.accepts_vcpus(9));
    assert!(v2.accepts_memory(MIN_MEMORY_BYTES));
    assert!(v2.accepts_memory(V2_MAX_MEMORY_BYTES));
    assert!(!v2.accepts_memory(MIN_MEMORY_BYTES + 1));
    assert!(!v2.accepts_memory(V2_MAX_MEMORY_BYTES + MEMORY_STEP_BYTES));
    assert!(!MachineContract::V1.accepts_memory(V1_MAX_MEMORY_BYTES + MEMORY_STEP_BYTES));
}
