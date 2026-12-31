use super::*;

const GIB: u64 = 1024 * 1024 * 1024;

#[test]
fn small_swapless_guest_remounts_tmpfs_up_to_2g_and_scales_writeback() {
    let plan = plan_rescale(
        MemorySnapshot {
            mem_total: 4 * GIB - 32 * MIB,
            swap_total: 0,
        },
        true,
    );
    assert_eq!(plan.writeback, WritebackAction::SetCaps(GIB));
    assert_eq!(
        plan.tmp,
        TmpAction::Remount("size=2032m,mode=1777".to_owned())
    );

    let six_gib = plan_rescale(
        MemorySnapshot {
            mem_total: 6 * GIB,
            swap_total: 0,
        },
        true,
    );
    assert_eq!(
        six_gib.tmp,
        TmpAction::Remount("size=2048m,mode=1777".to_owned()),
        "capped at 2 GiB when swapless"
    );
}

#[test]
fn large_swapless_guest_skips_tmpfs_remount_but_scales_dirty_bytes() {
    // Empirical G40-v12 (16 GiB, Swap: 0) rule: never remount /tmp tmpfs to 50%.
    let sixteen_gib = plan_rescale(
        MemorySnapshot {
            mem_total: 16 * GIB - 64 * MIB,
            swap_total: 0,
        },
        true,
    );
    assert_eq!(sixteen_gib.writeback, WritebackAction::SetCaps(4 * GIB));
    assert_eq!(sixteen_gib.tmp, TmpAction::Skip);

    let eight_gib = plan_rescale(
        MemorySnapshot {
            mem_total: 8 * GIB,
            swap_total: 0,
        },
        true,
    );
    assert_eq!(eight_gib.writeback, WritebackAction::SetCaps(2 * GIB));
    assert_eq!(eight_gib.tmp, TmpAction::Skip);
}

#[test]
fn large_guest_with_swap_remounts_tmpfs_to_50_percent() {
    let plan = plan_rescale(
        MemorySnapshot {
            mem_total: 16 * GIB,
            swap_total: 4 * GIB,
        },
        true,
    );
    assert_eq!(plan.writeback, WritebackAction::SetCaps(4 * GIB));
    assert_eq!(
        plan.tmp,
        TmpAction::Remount("size=50%,mode=1777".to_owned())
    );
}

#[test]
fn overlay_tmp_is_never_remounted_while_writeback_still_scales() {
    let plan = plan_rescale(
        MemorySnapshot {
            mem_total: 16 * GIB,
            swap_total: 0,
        },
        false,
    );
    assert_eq!(plan.writeback, WritebackAction::SetCaps(4 * GIB));
    assert_eq!(plan.tmp, TmpAction::Skip);
}

#[test]
fn shrinking_below_writeback_floor_restores_defaults() {
    let plan = plan_rescale(
        MemorySnapshot {
            mem_total: 512 * MIB,
            swap_total: 0,
        },
        false,
    );
    assert_eq!(plan.writeback, WritebackAction::RestoreDefaults);
    assert_eq!(plan.tmp, TmpAction::Skip);
}

#[test]
fn parses_meminfo_and_mountinfo_correctly() {
    let mem = parse_meminfo("MemTotal:       16384000 kB\nSwapTotal:             0 kB\n")
        .expect("meminfo");
    assert_eq!(mem.mem_total, 16_384_000 * 1024);
    assert_eq!(mem.swap_total, 0);

    let tmpfs_info = "\
22 1 253:0 / / rw,relatime - overlay overlay rw
44 22 0:31 / /tmp rw,nosuid,nodev - tmpfs tmpfs rw,size=262144k
";
    assert!(is_tmp_mounted_tmpfs(tmpfs_info));

    let overlay_info = "\
22 1 253:0 / / rw,relatime - overlay overlay rw
44 22 0:31 / /tmp rw,nosuid,nodev - tmpfs tmpfs rw
45 44 253:1 / /tmp rw,relatime - overlay overlay rw
";
    assert!(!is_tmp_mounted_tmpfs(overlay_info));
}
