//! D1: the writeback cap in bytes.
//!
//! The kernel honours `dirty_bytes` only while both ratios are zero, and it flushes the dirty set
//! at the threshold rather than throttling writers, so a run that crosses the threshold pauses for
//! a write-out it did not ask for. Capping the set in bytes removes that pause on the large shape;
//! the ratios are zeroed first so the byte cap is the one that governs.

use std::path::Path;

use super::{DIRTY_EXPIRE_CENTISECS, SYSCTLS, dirty_background, write_sysctl, write_sysctl_in};

const EXPIRE: &str = "vm/dirty_expire_centisecs";
/// The age limit of a machine that serves a durable volume, which is the kernel's own default.
const VOLUME_DIRTY_EXPIRE_CENTISECS: u64 = 3_000;
/// Linux default dirty ratios restored when memory shrinks to small shapes (`<= 768 MiB`).
const DEFAULT_DIRTY_RATIO: u64 = 20;
const DEFAULT_DIRTY_BACKGROUND_RATIO: u64 = 10;

/// Byte-cap sysctls written after memory hotplug without altering `vm/dirty_expire_centisecs`,
/// preserving any durable volume's `write_back_soon` age limit.
fn cap_only_policy(cap_bytes: u64) -> [(&'static str, u64); 4] {
    [
        ("vm/dirty_ratio", 0),
        ("vm/dirty_background_ratio", 0),
        ("vm/dirty_bytes", cap_bytes),
        ("vm/dirty_background_bytes", dirty_background(cap_bytes)),
    ]
}

/// The complete writeback policy for a cap of `cap_bytes`, in the order it must be written.
///
/// Ratios come first because the kernel ignores a byte cap while a non-zero ratio sits beside it.
fn policy(cap_bytes: u64) -> [(&'static str, u64); 5] {
    let [r, br, b, bb] = cap_only_policy(cap_bytes);
    [r, br, b, bb, (EXPIRE, DIRTY_EXPIRE_CENTISECS)]
}

/// Updates only `dirty_ratio`, `dirty_background_ratio`, `dirty_bytes`, and
/// `dirty_background_bytes` for post-hotplug memory scaling, leaving `dirty_expire_centisecs`
/// untouched.
///
/// # Errors
///
/// Returns a short reason for the first sysctl that could not be written.
pub(crate) fn apply_caps(cap_bytes: u64) -> Result<(), String> {
    apply_caps_in(Path::new(SYSCTLS), cap_bytes)
}

pub(crate) fn apply_caps_in(sysctls: &Path, cap_bytes: u64) -> Result<(), String> {
    for (name, value) in cap_only_policy(cap_bytes) {
        write_sysctl_in(sysctls, name, value)?;
    }
    Ok(())
}

/// Restores stock ratio-based writeback throttling when memory shrinks below the byte-cap floor.
///
/// # Errors
///
/// Returns a short reason for the first sysctl that could not be written.
pub(crate) fn restore_defaults() -> Result<(), String> {
    restore_defaults_in(Path::new(SYSCTLS))
}

pub(crate) fn restore_defaults_in(sysctls: &Path) -> Result<(), String> {
    for (name, value) in [
        ("vm/dirty_bytes", 0),
        ("vm/dirty_background_bytes", 0),
        ("vm/dirty_ratio", DEFAULT_DIRTY_RATIO),
        ("vm/dirty_background_ratio", DEFAULT_DIRTY_BACKGROUND_RATIO),
    ] {
        write_sysctl_in(sysctls, name, value)?;
    }
    Ok(())
}

/// Writes the complete writeback policy for a cap of `cap_bytes`.
///
/// # Errors
///
/// Returns a short reason for the first sysctl that could not be written.
pub(super) fn apply(cap_bytes: u64) -> Result<(), String> {
    for (name, value) in policy(cap_bytes) {
        write_sysctl(name, value)?;
    }
    Ok(())
}

/// Puts the age limit back to the kernel's default for a machine that serves a durable volume.
///
/// The hour the capture was given suits a private head, which ends with its machine. A volume
/// outlives it, so what waits in memory is what a crash or a forced end takes from the customer.
///
/// # Errors
///
/// Returns a short reason when the sysctl could not be written.
pub fn write_back_soon() -> Result<(), String> {
    write_back_soon_in(Path::new(SYSCTLS))
}

fn write_back_soon_in(sysctls: &Path) -> Result<(), String> {
    write_sysctl_in(sysctls, EXPIRE, VOLUME_DIRTY_EXPIRE_CENTISECS)
}

#[cfg(test)]
mod tests {
    use super::*;

    const GIB: u64 = 1024 * 1024 * 1024;

    #[test]
    fn the_block_zeroes_both_ratios_first_then_sets_the_byte_cap() {
        let block = policy(4 * GIB);
        assert_eq!(
            block,
            [
                ("vm/dirty_ratio", 0),
                ("vm/dirty_background_ratio", 0),
                ("vm/dirty_bytes", 4 * GIB),
                ("vm/dirty_background_bytes", 3 * GIB),
                ("vm/dirty_expire_centisecs", 360_000),
            ]
        );
    }

    #[test]
    fn a_volume_ends_the_hour_a_large_machine_lets_writes_wait() {
        let sysctls = tempfile::tempdir().expect("directory");
        std::fs::create_dir(sysctls.path().join("vm")).expect("vm");
        for (name, value) in policy(4 * GIB) {
            write_sysctl_in(sysctls.path(), name, value).expect(name);
        }

        write_back_soon_in(sysctls.path()).expect("the age limit");

        let read = |name: &str| std::fs::read_to_string(sysctls.path().join(name)).expect("value");
        let seconds = read("vm/dirty_expire_centisecs")
            .parse::<u64>()
            .expect("a number")
            / 100;
        assert!(seconds <= 30, "writes wait {seconds} s");
        assert_eq!(read("vm/dirty_bytes"), (4 * GIB).to_string());
    }

    #[test]
    fn hotplug_cap_rescale_preserves_volume_dirty_expire_centisecs() {
        let sysctls = tempfile::tempdir().expect("directory");
        std::fs::create_dir(sysctls.path().join("vm")).expect("vm");
        write_back_soon_in(sysctls.path()).expect("volume age limit");

        apply_caps_in(sysctls.path(), 2 * GIB).expect("rescale caps");

        let read = |name: &str| std::fs::read_to_string(sysctls.path().join(name)).expect("value");
        assert_eq!(read("vm/dirty_ratio"), "0");
        assert_eq!(read("vm/dirty_background_ratio"), "0");
        assert_eq!(read("vm/dirty_bytes"), (2 * GIB).to_string());
        assert_eq!(read("vm/dirty_background_bytes"), (3 * GIB / 2).to_string());
        assert_eq!(
            read("vm/dirty_expire_centisecs"),
            VOLUME_DIRTY_EXPIRE_CENTISECS.to_string(),
            "durable volume expire time must never be clobbered"
        );

        restore_defaults_in(sysctls.path()).expect("restore defaults");
        assert_eq!(read("vm/dirty_bytes"), "0");
        assert_eq!(read("vm/dirty_ratio"), "20");
        assert_eq!(read("vm/dirty_background_ratio"), "10");
    }
}
