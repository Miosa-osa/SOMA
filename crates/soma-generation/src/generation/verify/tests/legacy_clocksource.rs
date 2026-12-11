//! Backwards-compatible admission of legacy `clocksource=kvm-clock` Generations paired strictly
//! with their matching legacy machine contract digest.

use crate::generation::{contracts, manifest::fixture, request::CompilerProfile};

use super::{Incompatibility, MIB, require_profile};

fn profile_for(policy: u16) -> CompilerProfile {
    let mut profile =
        CompilerProfile::from_policy_version(policy).expect("supported compiler policy");
    profile.overlay_capacities = vec![256 * MIB, 1024 * MIB];
    profile
}

fn fixture_for_policy(
    policy: u16,
) -> (
    crate::generation::manifest::GenerationManifest,
    CompilerProfile,
) {
    let profile = profile_for(policy);
    let version = profile.machine_contract.version();
    let mut manifest = match version {
        1 => fixture::profile_v1(),
        3 => fixture::profile_v3(),
        _ => fixture::profile_v2(),
    };
    manifest.compiler_policy_version = policy;
    manifest.machine_contract = contracts::machine_contract_for(version).expect("contract");
    manifest.command_line =
        contracts::kernel_command_line_for(manifest.device_set(), version).expect("cmdline");
    (manifest, profile)
}

#[test]
fn legacy_pre_kvm_clock_pair_is_admitted_for_every_compiler_policy() {
    for policy in 1..=8 {
        let (mut manifest, profile) = fixture_for_policy(policy);
        let version = profile.machine_contract.version();
        let devices = manifest.device_set();

        assert_eq!(
            require_profile(&manifest, &profile).map_err(|e| e.incompatibility()),
            Ok(()),
            "current policy {policy} (contract v{version}) manifest must be admitted"
        );

        assert!(
            !String::from_utf8_lossy(&manifest.command_line).contains("clocksource=kvm-clock"),
            "current cmdline must omit clocksource=kvm-clock"
        );
        let legacy_cmdline =
            contracts::legacy_kernel_command_line_for(devices, version).expect("legacy cmdline");
        let legacy_contract =
            contracts::legacy_machine_contract_for(version).expect("legacy contract");
        assert!(
            String::from_utf8_lossy(&legacy_cmdline).contains("clocksource=kvm-clock"),
            "legacy cmdline must carry clocksource=kvm-clock"
        );
        manifest.command_line = legacy_cmdline;
        manifest.machine_contract = legacy_contract;
        assert_eq!(
            require_profile(&manifest, &profile).map_err(|e| e.incompatibility()),
            Ok(()),
            "legacy kvm-clock policy {policy} (contract v{version}) manifest must be admitted"
        );
    }
}

#[test]
fn mixed_legacy_and_kvm_clock_pairs_are_refused() {
    for policy in [1_u16, 2, 3, 5, 6, 8] {
        let (base, profile) = fixture_for_policy(policy);
        let version = profile.machine_contract.version();
        let devices = base.device_set();

        let mut mixed_a = base.clone();
        mixed_a.command_line =
            contracts::legacy_kernel_command_line_for(devices, version).expect("legacy cmdline");
        assert_eq!(
            require_profile(&mixed_a, &profile)
                .expect_err("mixed")
                .incompatibility(),
            Some(Incompatibility::ContractStatement)
        );

        let mut mixed_b = base.clone();
        mixed_b.machine_contract =
            contracts::legacy_machine_contract_for(version).expect("legacy contract");
        assert_eq!(
            require_profile(&mixed_b, &profile)
                .expect_err("mixed")
                .incompatibility(),
            Some(Incompatibility::ContractStatement)
        );

        let mut altered = base;
        altered.command_line.extend_from_slice(b" debug");
        assert_eq!(
            require_profile(&altered, &profile)
                .expect_err("altered")
                .incompatibility(),
            Some(Incompatibility::CommandLine)
        );
    }
}
