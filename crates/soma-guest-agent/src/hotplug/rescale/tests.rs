use std::{cell::Cell, os::unix::fs::MetadataExt as _};

use super::*;

const GIB: u64 = 1024 * 1024 * 1024;

#[test]
fn small_swapless_guest_remounts_tmpfs_up_to_2g_and_scales_writeback() {
    for tmp_is_empty in [true, false] {
        let plan = plan_rescale(
            MemorySnapshot {
                mem_total: 4 * GIB - 32 * MIB,
                swap_total: 0,
            },
            true,
            tmp_is_empty,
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
            tmp_is_empty,
        );
        assert_eq!(
            six_gib.tmp,
            TmpAction::Remount("size=2048m,mode=1777".to_owned()),
            "capped at 2 GiB when swapless"
        );
    }
}

#[test]
fn large_swapless_guest_unmounts_empty_tmpfs_to_overlay_and_scales_dirty_bytes() {
    // Empirical G40-v12/v13 (16 GiB, Swap: 0) rule: never remount /tmp tmpfs to 50%; unmount an
    // empty tmpfs back to overlay so large builds get disk-backed capacity and reclaimable cache.
    let sixteen_gib = plan_rescale(
        MemorySnapshot {
            mem_total: 16 * GIB - 64 * MIB,
            swap_total: 0,
        },
        true,
        true,
    );
    assert_eq!(sixteen_gib.writeback, WritebackAction::SetCaps(4 * GIB));
    assert_eq!(sixteen_gib.tmp, TmpAction::UnmountToOverlay);

    let eight_gib = plan_rescale(
        MemorySnapshot {
            mem_total: 8 * GIB,
            swap_total: 0,
        },
        true,
        true,
    );
    assert_eq!(eight_gib.writeback, WritebackAction::SetCaps(2 * GIB));
    assert_eq!(eight_gib.tmp, TmpAction::UnmountToOverlay);
}

#[test]
fn large_swapless_guest_skips_unmount_when_tmpfs_is_not_empty() {
    let plan = plan_rescale(
        MemorySnapshot {
            mem_total: 16 * GIB,
            swap_total: 0,
        },
        true,
        false,
    );
    assert_eq!(plan.writeback, WritebackAction::SetCaps(4 * GIB));
    assert_eq!(plan.tmp, TmpAction::Skip);
}

#[test]
fn large_guest_with_swap_remounts_tmpfs_to_50_percent_and_never_unmounts() {
    for tmp_is_empty in [true, false] {
        let plan = plan_rescale(
            MemorySnapshot {
                mem_total: 16 * GIB,
                swap_total: 4 * GIB,
            },
            true,
            tmp_is_empty,
        );
        assert_eq!(plan.writeback, WritebackAction::SetCaps(4 * GIB));
        assert_eq!(
            plan.tmp,
            TmpAction::Remount("size=50%,mode=1777".to_owned())
        );
    }
}

#[test]
fn overlay_tmp_is_never_remounted_or_unmounted_while_writeback_still_scales() {
    let plan = plan_rescale(
        MemorySnapshot {
            mem_total: 16 * GIB,
            swap_total: 0,
        },
        false,
        true,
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
        true,
    );
    assert_eq!(plan.writeback, WritebackAction::RestoreDefaults);
    assert_eq!(plan.tmp, TmpAction::Skip);
}

#[test]
fn unmount_tmp_to_overlay_requires_empty_dir_and_sets_sticky_mode_only_on_success() {
    let root = tempfile::tempdir().expect("tempdir");
    let tmp = root.path().join("tmp");
    fs::create_dir(&tmp).expect("create tmp");
    fs::set_permissions(&tmp, fs::Permissions::from_mode(0o755)).expect("seed mode");

    // Busy unmount fails safe and leaves permissions untouched.
    let called = Cell::new(false);
    unmount_tmp_to_overlay(&tmp, |_| {
        called.set(true);
        Err(mounts::Errno(libc::EBUSY))
    });
    assert!(called.get());
    assert_eq!(fs::metadata(&tmp).expect("meta").mode() & 0o7777, 0o755);

    // Successful unmount on an empty directory sets sticky world-writable 01777.
    let called = Cell::new(false);
    unmount_tmp_to_overlay(&tmp, |target| {
        called.set(true);
        assert_eq!(target, tmp.to_str().expect("utf-8"));
        Ok(())
    });
    assert!(called.get());
    assert_eq!(fs::metadata(&tmp).expect("meta").mode() & 0o7777, 0o1777);

    // Non-empty directory skips unmount altogether and preserves existing files.
    fs::write(tmp.join("live.lock"), b"busy").expect("seed file");
    let called = Cell::new(false);
    unmount_tmp_to_overlay(&tmp, |_| {
        called.set(true);
        Ok(())
    });
    assert!(!called.get());
    assert!(tmp.join("live.lock").is_file());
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

#[test]
fn rescale_now_bypasses_check_interval_after_primed_hotplug() {
    let mut state = RescaleState {
        last_checked: None,
        last_mem_total: 0,
    };
    let t0 = Instant::now();
    let boot = MemorySnapshot {
        mem_total: 2 * GIB,
        swap_total: 0,
    };
    assert_eq!(
        state.record_if_changed(t0, false, || Some(boot)),
        Some(boot)
    );

    // Simulate a fast primed claim hotplugging +14 GiB within CHECK_INTERVAL (250 ms).
    let t1 = t0 + Duration::from_millis(50);
    let hotplugged = MemorySnapshot {
        mem_total: 16 * GIB - 64 * MIB,
        swap_total: 0,
    };
    let read_called = Cell::new(false);
    assert_eq!(
        state.record_if_changed(t1, false, || {
            read_called.set(true);
            Some(hotplugged)
        }),
        None,
        "rate-limited path stays throttled inside CHECK_INTERVAL"
    );
    assert!(!read_called.get(), "throttled call skips reading meminfo");

    let observed = state
        .record_if_changed(t1, true, || Some(hotplugged))
        .expect("rescale_now bypasses CHECK_INTERVAL");
    assert_eq!(observed, hotplugged);
    let plan = plan_rescale(observed, true, true);
    assert_eq!(plan.writeback, WritebackAction::SetCaps(4 * GIB));
    assert_eq!(plan.tmp, TmpAction::UnmountToOverlay);

    // Repeating with unchanged MemTotal is a no-op even when forced.
    assert_eq!(state.record_if_changed(t1, true, || Some(hotplugged)), None);
}
