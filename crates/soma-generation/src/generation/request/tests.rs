use super::{CompilerProfile, ProfileLimits};
use crate::generation::manifest::{PersistenceBinding, STEP_A_PERSISTENCE_PATHS};
use soma_kvm::MachineContract;

#[test]
fn each_profile_declares_the_bounds_of_its_own_contract() {
    for profile in [
        CompilerProfile::v1(),
        CompilerProfile::v2(),
        CompilerProfile::v3(),
        CompilerProfile::v4(),
        CompilerProfile::v5(),
        CompilerProfile::v6(),
        CompilerProfile::v7(),
        CompilerProfile::v8(),
        CompilerProfile::v9(),
    ] {
        let contract = profile.machine_contract;
        let limits = ProfileLimits::for_version(profile.policy_version)
            .expect("each profile declares its machine limits");
        assert_eq!(limits.max_vcpus, contract.max_vcpus());
        assert_eq!(
            limits.max_memory_mib * 1024 * 1024,
            contract.max_memory_bytes()
        );
    }
    // Version 4 is version 3's machine plus a declared device and no new machine, so its bounds
    // are version 3's rather than a version of their own.
    assert_eq!(
        ProfileLimits::for_version(4),
        ProfileLimits::for_version(MachineContract::V3.version())
    );
    assert_eq!(CompilerProfile::v1().machine_contract, MachineContract::V1);
    assert_eq!(CompilerProfile::v2().machine_contract, MachineContract::V2);
    assert!(CompilerProfile::v1().validate().is_ok());
    assert!(CompilerProfile::v2().validate().is_ok());
    assert_eq!(CompilerProfile::v3().machine_contract, MachineContract::V3);
    assert!(CompilerProfile::v3().validate().is_ok());
    assert_eq!(CompilerProfile::v5().machine_contract, MachineContract::V4);
    assert!(CompilerProfile::v5().validate().is_ok());
    assert_eq!(CompilerProfile::v6().machine_contract, MachineContract::V5);
    assert!(CompilerProfile::v6().validate().is_ok());
    assert_eq!(CompilerProfile::v8().machine_contract, MachineContract::V6);
    assert!(CompilerProfile::v8().validate().is_ok());
    assert_eq!(CompilerProfile::v9().machine_contract, MachineContract::V7);
    assert!(CompilerProfile::v9().validate().is_ok());
    assert_eq!(
        CompilerProfile::from_policy_version(9),
        Some(CompilerProfile::v9())
    );
}

#[test]
fn a_host_admits_version_three_now_that_the_machine_builds_its_device() {
    assert_eq!(
        CompilerProfile::from_policy_version(2),
        Some(CompilerProfile::v2())
    );
    assert_eq!(
        CompilerProfile::from_policy_version(3),
        Some(CompilerProfile::v3())
    );
    assert_eq!(
        CompilerProfile::from_policy_version(4),
        Some(CompilerProfile::v4())
    );
}

#[test]
fn the_large_disk_profile_admits_a_160_gib_class_without_changing_older_profiles() {
    const LARGE_CLASS: u64 = 160 * 1024 * 1024 * 1024;
    let large_disk = CompilerProfile::v7();
    assert_eq!(large_disk.overlay_capacities.last(), Some(&LARGE_CLASS));
    assert!(
        !CompilerProfile::v6()
            .overlay_capacities
            .contains(&LARGE_CLASS)
    );
    assert!(large_disk.validate().is_ok());
}

#[test]
fn the_v4_profile_declares_the_durable_volume_over_version_threes_machine() {
    let profile = CompilerProfile::v4();
    assert!(profile.validate().is_ok());
    assert_eq!(profile.machine_contract, MachineContract::V3);
    assert_eq!(profile.hotplug_bytes, super::DEFAULT_HOTPLUG_BYTES);
    assert_eq!(
        profile.persistence,
        PersistenceBinding {
            enabled: true,
            size_class_gib: super::super::manifest::DEFAULT_VOLUME_CLASS_GIB,
            paths: STEP_A_PERSISTENCE_PATHS
                .iter()
                .map(|path| (*path).to_owned())
                .collect(),
        }
    );
    // A version this build knows is admitted, and no earlier profile changes at all.
    assert_eq!(
        CompilerProfile::from_policy_version(10),
        None,
        "a version with no profile is refused rather than admitted under the wrong one"
    );
    for earlier in [
        CompilerProfile::v1(),
        CompilerProfile::v2(),
        CompilerProfile::v3(),
    ] {
        assert!(
            !earlier.persistence.enabled,
            "profile {:?} must build no durable volume",
            earlier.policy_version
        );
        assert_eq!(earlier.persistence, PersistenceBinding::default());
    }
}

#[test]
fn a_profile_whose_contract_and_policy_version_disagree_is_refused() {
    let mut profile = CompilerProfile::v1();
    profile.machine_contract = MachineContract::V2;
    assert!(profile.validate().is_err());
}

#[test]
fn the_v3_profile_is_a_live_resize_policy_so_its_kernel_must_carry_the_memory_driver() {
    use crate::generation::kernel_config::LIVE_RESIZE_POLICY_VERSION;
    assert!(CompilerProfile::v3().policy_version >= LIVE_RESIZE_POLICY_VERSION);
    assert!(CompilerProfile::v2().policy_version < LIVE_RESIZE_POLICY_VERSION);
}

#[test]
fn a_hotplug_region_belongs_to_the_profile_whose_machine_has_the_memory_device() {
    use super::{DEFAULT_HOTPLUG_BYTES, HOTPLUG_BLOCK_BYTES};
    assert_eq!(CompilerProfile::v1().hotplug_bytes, 0);
    assert_eq!(CompilerProfile::v2().hotplug_bytes, 0);
    assert_eq!(CompilerProfile::v3().hotplug_bytes, DEFAULT_HOTPLUG_BYTES);
    assert!(
        CompilerProfile::v2()
            .with_hotplug_bytes(HOTPLUG_BLOCK_BYTES)
            .validate()
            .is_err()
    );
    assert!(
        CompilerProfile::v3()
            .with_hotplug_bytes(0)
            .validate()
            .is_err()
    );
    assert!(
        CompilerProfile::v3()
            .with_hotplug_bytes(HOTPLUG_BLOCK_BYTES + 1)
            .validate()
            .is_err()
    );
    assert!(
        CompilerProfile::v3()
            .with_hotplug_bytes(HOTPLUG_BLOCK_BYTES)
            .validate()
            .is_ok()
    );
}

#[test]
fn version_3_admits_the_default_writable_class_and_version_2_does_not() {
    let ten_gib = 10 * 1024 * 1024 * 1024;
    assert!(CompilerProfile::v3().overlay_capacities.contains(&ten_gib));
    assert!(!CompilerProfile::v2().overlay_capacities.contains(&ten_gib));
    assert!(CompilerProfile::v3().validate().is_ok());
}

#[test]
fn version_3_admits_the_forty_gigabyte_class_and_older_profiles_do_not() {
    let forty_gib = 40 * 1024 * 1024 * 1024;
    assert!(
        CompilerProfile::v3()
            .overlay_capacities
            .contains(&forty_gib)
    );
    assert!(
        !CompilerProfile::v2()
            .overlay_capacities
            .contains(&forty_gib)
    );
    assert!(CompilerProfile::v3().validate().is_ok());
}

#[test]
fn extra_volume_slots_on_compiler_profile_require_persistence_and_stay_within_four() {
    for slots in 0..=4_u8 {
        assert!(
            CompilerProfile::v4()
                .with_extra_volume_slots(slots)
                .validate()
                .is_ok(),
            "v4 with {slots} extra slots"
        );
        assert!(
            CompilerProfile::v9()
                .with_persistence()
                .with_extra_volume_slots(slots)
                .validate()
                .is_ok(),
            "v9 persistent with {slots} extra slots"
        );
    }
    assert!(
        CompilerProfile::v4()
            .with_extra_volume_slots(5)
            .validate()
            .is_err()
    );
    assert!(
        CompilerProfile::v3()
            .with_extra_volume_slots(1)
            .validate()
            .is_err()
    );
    assert!(
        CompilerProfile::v9()
            .with_extra_volume_slots(1)
            .validate()
            .is_err(),
        "non-persistent policy 9 cannot declare extra volume slots"
    );
}
