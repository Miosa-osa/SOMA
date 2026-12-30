//! What the Generation told this guest it has, read from the kernel command line.
//!
//! The command line is composed by the machine layer from the same device set that decided
//! which devices to build, so it is the guest's copy of that decision rather than a second
//! opinion about it. A machine with no private overlay names no upper and the guest mounts its
//! root read-only; a machine with no network device names no interface and the guest performs
//! no network repair. Probing for the devices instead would make a device that failed to appear
//! indistinguishable from one that was never built.

use std::fs;

/// The command-line argument naming the private overlay head.
pub const UPPER_ARGUMENT: &str = "soma.upper=";
/// The command-line argument naming the network interface.
pub const NET_ARGUMENT: &str = "soma.net=";
/// The command-line argument naming the durable data volume.
pub const VOLUME_ARGUMENT: &str = "soma.volume=";
/// The command-line argument naming the number of extra dynamic data-volume slots (`0..=4`).
pub const EXTRA_VOLUMES_ARGUMENT: &str = "soma.extra_volumes=";

const CMDLINE: &str = "/proc/cmdline";

/// The optional devices this machine was built with.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Declared {
    /// Whether the machine has a private writable overlay to compose a writable root from.
    pub overlay: bool,
    /// Whether the machine has a network device to repair.
    pub net: bool,
    /// Whether the machine has a durable data volume at `/dev/vdc`.
    pub volume: bool,
    /// Number of extra dynamic data-volume slots (`/dev/vdd` through `/dev/vdg`, `0..=4`).
    pub extra_volumes: u8,
}

impl Declared {
    /// Reads the declaration from the mounted procfs.
    ///
    /// An unreadable command line declares nothing, which is the smaller machine: a guest that
    /// then waits for an overlay it was never given would hang instead of failing.
    #[must_use]
    pub fn from_proc() -> Self {
        fs::read_to_string(CMDLINE).map_or_else(|_| Self::default(), |line| Self::parse(&line))
    }

    /// Parses one command line.
    #[must_use]
    pub fn parse(line: &str) -> Self {
        let mut declared = Self::default();
        for argument in line.split_ascii_whitespace() {
            declared.overlay |= argument.starts_with(UPPER_ARGUMENT);
            declared.net |= argument.starts_with(NET_ARGUMENT);
            declared.volume |= argument.starts_with(VOLUME_ARGUMENT);
            if let Some(count) = argument.strip_prefix(EXTRA_VOLUMES_ARGUMENT)
                && let Ok(parsed) = count.parse::<u8>()
                && parsed <= soma_guest::EXTRA_VOLUME_SLOT_COUNT
            {
                declared.extra_volumes = parsed;
            }
        }
        if !declared.volume {
            declared.extra_volumes = 0;
        }
        declared
    }

    /// How many virtio block devices this machine has.
    ///
    /// The root is never optional, so the count is one plus each optional device that was
    /// declared. It is a count rather than a set because the wait compares the guest's actual
    /// `/sys/block` set against the declared one and a count cannot name an order.
    #[must_use]
    pub const fn block_devices(self) -> usize {
        let mut count = 1;
        if self.overlay {
            count += 1;
        }
        if self.volume {
            count += 1;
        }
        count + self.extra_volumes as usize
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_full_line_declares_both_optional_devices() {
        let declared = Declared::parse(
            "console=ttyS0 rdinit=/init soma.lower=/dev/vda soma.upper=/dev/vdb soma.net=eth0",
        );
        assert_eq!(
            declared,
            Declared {
                overlay: true,
                net: true,
                volume: false,
                extra_volumes: 0,
            }
        );
        assert_eq!(declared.block_devices(), 2);
    }

    #[test]
    fn a_volume_is_declared_only_by_its_own_argument() {
        let declared =
            Declared::parse("soma.lower=/dev/vda soma.upper=/dev/vdb soma.volume=/dev/vdc");
        assert!(declared.volume);
        assert_eq!(declared.block_devices(), 3);
        // A line that carries the volume but no overlay is three minus the overlay, and the
        // volume still counts.
        let volume_only = Declared::parse("soma.lower=/dev/vda soma.volume=/dev/vdc");
        assert!(volume_only.volume);
        assert!(!volume_only.overlay);
        assert_eq!(volume_only.block_devices(), 2);
    }

    #[test]
    fn a_read_only_line_declares_one_block_device_and_no_network() {
        let declared = Declared::parse("console=ttyS0 rdinit=/init soma.lower=/dev/vda");
        assert_eq!(
            declared,
            Declared {
                overlay: false,
                net: false,
                volume: false,
                extra_volumes: 0,
            }
        );
        assert_eq!(declared.block_devices(), 1);
    }

    #[test]
    fn a_prefix_of_an_argument_is_not_that_argument() {
        // `soma.lower=` must not be mistaken for `soma.upper=`, and no argument that merely
        // contains the text counts: only one that starts with it does.
        let declared = Declared::parse("soma.lower=/dev/vda notsoma.upper=/dev/vdb");
        assert!(!declared.overlay);
        assert!(!declared.net);
    }

    #[test]
    fn extra_volumes_count_is_bounded_and_requires_slot_six_volume() {
        let with_four = Declared::parse(
            "soma.lower=/dev/vda soma.upper=/dev/vdb soma.volume=/dev/vdc soma.extra_volumes=4",
        );
        assert_eq!(with_four.extra_volumes, 4);
        assert_eq!(with_four.block_devices(), 7);

        let zero = Declared::parse(
            "soma.lower=/dev/vda soma.upper=/dev/vdb soma.volume=/dev/vdc soma.extra_volumes=0",
        );
        assert_eq!(zero.extra_volumes, 0);
        assert_eq!(zero.block_devices(), 3);

        let out_of_range = Declared::parse(
            "soma.lower=/dev/vda soma.upper=/dev/vdb soma.volume=/dev/vdc soma.extra_volumes=5",
        );
        assert_eq!(out_of_range.extra_volumes, 0);

        let without_vdc = Declared::parse("soma.lower=/dev/vda soma.extra_volumes=2");
        assert_eq!(without_vdc.extra_volumes, 0);
        assert_eq!(without_vdc.block_devices(), 1);
    }
}
