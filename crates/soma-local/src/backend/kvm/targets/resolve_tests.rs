//! Unit tests for PSS-aware primed pool memory accounting and aggregate slot caps.

use crate::prewarm::{MAX_TARGET_COUNT, MAX_TARGETS, PrewarmError, PrewarmTarget};

use super::{
    DEFAULT_MAX_SLOTS, DEFAULT_PER_VM_MIB, budget_for_host, check_budget, parse_max_slots,
    parse_per_vm_mib, primed_vm_mib, resolve_in_with_max_slots,
};

fn target(reference: &str, count: usize) -> PrewarmTarget {
    PrewarmTarget {
        reference: reference.to_owned(),
        count,
        memory_mib: None,
    }
}

#[test]
fn host_192_gib_allows_256_plus_primed_g10_targets_without_clamping() {
    // 192 GiB host -> 60% budget = 117,964 MiB.
    let budget = budget_for_host(Some(192 * 1024), None);
    assert_eq!(budget, 117_964);

    // 256 primed G10 (2048 MiB boot RAM) plus a typical multi-shape production fleet mix
    // (288 total primed VMs) commits only 288 * 64 = 18,432 MiB instead of 598,016 MiB.
    let fleet_mix = [
        (256, 2048),
        (12, 2048),
        (4, 2048),
        (8, 2048),
        (4, 4096),
        (4, 2048),
    ];
    let committed = check_budget(&fleet_mix, budget, DEFAULT_PER_VM_MIB)
        .expect("192 GiB host must admit 256+ primed G10 targets");
    assert_eq!(committed, 288 * DEFAULT_PER_VM_MIB);

    // Even 512 primed G10 targets fit comfortably on a 192 GiB host.
    let burst_512 = check_budget(&[(512, 2048)], budget, DEFAULT_PER_VM_MIB)
        .expect("192 GiB host must admit 512 primed G10 targets");
    assert_eq!(burst_512, 512 * DEFAULT_PER_VM_MIB);
}

#[test]
fn small_hosts_still_guard_against_oom() {
    // 1 GiB host -> 60% budget = 614 MiB: 9 primed VMs (576 MiB) fit, 10 (640 MiB) are refused.
    let budget_1g = budget_for_host(Some(1024), None);
    assert_eq!(budget_1g, 614);
    assert_eq!(
        check_budget(&[(9, 2048)], budget_1g, DEFAULT_PER_VM_MIB),
        Ok(9 * DEFAULT_PER_VM_MIB)
    );
    assert_eq!(
        check_budget(&[(10, 2048)], budget_1g, DEFAULT_PER_VM_MIB),
        Err(PrewarmError::BudgetExceeded {
            budget_mib: 614,
            requested_mib: 640,
        })
    );

    // 4 GiB host -> 60% budget = 2,457 MiB: 38 fit, 64 are refused.
    let budget_4g = budget_for_host(Some(4 * 1024), None);
    assert_eq!(
        check_budget(&[(38, 2048)], budget_4g, DEFAULT_PER_VM_MIB),
        Ok(38 * DEFAULT_PER_VM_MIB)
    );
    assert_eq!(
        check_budget(&[(64, 2048)], budget_4g, DEFAULT_PER_VM_MIB),
        Err(PrewarmError::BudgetExceeded {
            budget_mib: budget_4g,
            requested_mib: 64 * DEFAULT_PER_VM_MIB,
        })
    );
}

#[test]
fn explicit_budget_and_per_vm_overrides_are_respected_and_clamped() {
    // Explicit SOMA_PREWARM_BUDGET_MIB wins over host RAM percentage.
    assert_eq!(budget_for_host(Some(256 * 1024), Some("1024")), 1024);
    assert_eq!(budget_for_host(Some(256 * 1024), Some(" 0 ")), 0);
    assert_eq!(
        budget_for_host(Some(256 * 1024), Some("bad")),
        256 * 1024 * 60 / 100
    );

    // SOMA_PREWARM_PER_VM_MIB clamps 0 to 1 MiB so budget enforcement cannot be bypassed.
    assert_eq!(parse_per_vm_mib(None), DEFAULT_PER_VM_MIB);
    assert_eq!(parse_per_vm_mib(Some("")), DEFAULT_PER_VM_MIB);
    assert_eq!(parse_per_vm_mib(Some("invalid")), DEFAULT_PER_VM_MIB);
    assert_eq!(parse_per_vm_mib(Some("0")), 1);
    assert_eq!(parse_per_vm_mib(Some("32")), 32);
    assert_eq!(parse_per_vm_mib(Some("2048")), 2048);

    // Per-VM charge never exceeds the Generation's boot memory.
    assert_eq!(primed_vm_mib(2048, 64), 64);
    assert_eq!(primed_vm_mib(32, 64), 32);
    assert_eq!(primed_vm_mib(2048, 8192), 2048);
    assert_eq!(primed_vm_mib(2048, 0), 1);

    // Operators who want full boot-RAM accounting can opt in via a high per_vm_mib.
    assert_eq!(
        check_budget(&[(10, 4096), (5, 8192)], 100_000, u64::MAX),
        Ok(81_920)
    );
    assert_eq!(
        check_budget(&[(10, 4096), (5, 8192)], 81_919, u64::MAX),
        Err(PrewarmError::BudgetExceeded {
            budget_mib: 81_919,
            requested_mib: 81_920,
        })
    );
}

#[test]
fn aggregate_max_slots_enforces_hard_cap_across_targets() {
    let hard_max = MAX_TARGETS * MAX_TARGET_COUNT;
    assert_eq!(parse_max_slots(None), DEFAULT_MAX_SLOTS);
    assert_eq!(parse_max_slots(Some("bad")), DEFAULT_MAX_SLOTS);
    assert_eq!(parse_max_slots(Some("300")), 300);
    assert_eq!(parse_max_slots(Some("999999")), hard_max);

    let root = tempfile::tempdir().expect("tempdir");
    // Total count 300 exceeds max_slots 256 before any store lookup happens.
    let too_many = vec![target("g10", 200), target("g20", 100)];
    match resolve_in_with_max_slots(Some(root.path()), &too_many, 256) {
        Err(PrewarmError::InvalidTarget(reason)) => {
            assert!(
                reason.contains("max_slots"),
                "expected max_slots refusal, got {reason}"
            );
        }
        other => panic!("expected InvalidTarget, got {:?}", other.err()),
    }

    // Total count 256 passes shape validation and proceeds to store lookup (UnknownReference).
    let within = vec![target("g10", 200), target("g20", 56)];
    assert_eq!(
        resolve_in_with_max_slots(Some(root.path()), &within, 256).err(),
        Some(PrewarmError::UnknownReference("g10".to_owned()))
    );
}
