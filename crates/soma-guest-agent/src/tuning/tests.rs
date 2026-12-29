use super::*;

#[test]
fn nominal_ram_rounds_the_kernel_count_up_to_the_built_size() {
    // A sixteen-gigabyte machine reports about 15.996 GiB of `MemTotal`; the built size is 16.
    assert_eq!(nominal_ram_bytes(16 * GIB - 4096 * 1024), 16 * GIB);
    assert_eq!(nominal_ram_bytes(16 * GIB), 16 * GIB);
    assert_eq!(nominal_ram_bytes(1), GIB);
}

#[test]
fn the_writeback_cap_is_a_quarter_of_ram_with_a_four_gigabyte_ceiling() {
    assert_eq!(dirty_cap(GIB), 256 * 1024 * 1024);
    assert_eq!(dirty_cap(2 * GIB), 512 * 1024 * 1024);
    assert_eq!(dirty_cap(16 * GIB), DIRTY_CAP_CEILING_BYTES);
    assert_eq!(dirty_cap(64 * GIB), DIRTY_CAP_CEILING_BYTES);
}

#[test]
fn the_background_threshold_is_three_quarters_of_the_cap() {
    assert_eq!(dirty_background(DIRTY_CAP_CEILING_BYTES), 3 * GIB);
    assert_eq!(dirty_background(dirty_cap(2 * GIB)), 384 * 1024 * 1024);
    assert_eq!(dirty_background(dirty_cap(GIB)), 192 * 1024 * 1024);
}

#[test]
fn zram_is_a_quarter_of_ram() {
    assert_eq!(zram_bytes(16 * GIB), 4 * GIB);
    assert_eq!(zram_bytes(GIB), 256 * 1024 * 1024);
}

#[test]
fn writeback_applies_from_one_gib_while_zram_stays_gated_above_three_gib() {
    assert!(!writeback_applies(256 * 1024 * 1024));
    assert!(!writeback_applies(512 * 1024 * 1024));
    assert!(!writeback_applies(WRITEBACK_FLOOR_BYTES));
    assert!(writeback_applies(960 * 1024 * 1024));
    assert!(writeback_applies(2 * GIB - 40 * 1024 * 1024));
    // 3 GiB is machine contract v1's `ram-max`; zram stays gated on v2 shapes above it.
    assert!(!sizing_applies(256 * 1024 * 1024));
    assert!(!sizing_applies(2 * GIB));
    assert!(!sizing_applies(3 * GIB));
    assert!(sizing_applies(3 * GIB + 1));
    assert!(sizing_applies(16 * GIB));
}

#[test]
fn the_report_names_every_step_and_the_gate() {
    let report = |total_bytes, cap_bytes, zram| {
        Report {
            total_bytes,
            cap_bytes,
            zram,
            lockdown: None,
            hosts: None,
        }
        .to_string()
    };
    let large = report(16 * GIB, dirty_cap(16 * GIB), Zram::Enabled(4 * GIB));
    for needle in [
        "tune=large",
        "dirty_bytes=4294967296",
        "dirty_background_bytes=3221225472",
        "dirty_expire_centisecs=360000",
        "zram=enabled:4294967296",
        "lockdown=ok",
        "hosts=ok",
    ] {
        assert!(large.contains(needle), "{large}");
    }

    let medium = report(2 * GIB, dirty_cap(2 * GIB), Zram::NotApplicable);
    for needle in [
        "tune=writeback",
        "dirty_bytes=536870912",
        "dirty_background_bytes=402653184",
        "zram=n/a",
    ] {
        assert!(medium.contains(needle), "{medium}");
    }

    let small = report(256 * 1024 * 1024, 0, Zram::NotApplicable);
    assert!(
        small.contains("tune=none") && !small.contains("dirty_bytes"),
        "{small}"
    );
}
