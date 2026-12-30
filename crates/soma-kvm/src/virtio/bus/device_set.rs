//! Which optional device slots one machine declares.

use super::table::{EXTRA_VOLUME_SLOT_COUNT, Slot};

/// Which optional slots one machine declares, and therefore which devices it has at all.
///
/// The root block device, the vsock control device, and the entropy device are not represented
/// here because they are not optional: without a root there is no code to run, without vsock
/// there is no channel in or out, and without entropy a restored guest wakes with the
/// snapshot's stale generator state shared by every other Instance of that snapshot.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "the four optional devices are four independent capabilities, not a state machine"
)]
pub struct DeviceSet {
    overlay: bool,
    net: bool,
    mem: bool,
    volume: bool,
    extra_volumes: u8,
}

impl DeviceSet {
    /// The overlay and the network present: the surface every certified machine has.
    ///
    /// The memory device is not part of it. A machine that can be resized is a different machine
    /// with a different command line and device digest, so it is asked for with
    /// [`Self::with_mem`] and never appears by default.
    pub const FULL: Self = Self {
        overlay: true,
        net: true,
        mem: false,
        volume: false,
        extra_volumes: 0,
    };

    /// Every original slot present, the memory device included.
    pub const FULL_WITH_MEM: Self = Self {
        overlay: true,
        net: true,
        mem: true,
        volume: false,
        extra_volumes: 0,
    };

    /// The set a Generation gets from what it declared, without a memory device.
    #[must_use]
    pub const fn new(overlay: bool, net: bool) -> Self {
        Self {
            overlay,
            net,
            mem: false,
            volume: false,
            extra_volumes: 0,
        }
    }

    /// This set with the memory device declared or not.
    #[must_use]
    pub const fn with_mem(self, mem: bool) -> Self {
        Self { mem, ..self }
    }

    /// This set with the durable data volume declared or not.
    ///
    /// Disabling the durable volume also clears any extra data-volume slots so slot 6 (`/dev/vdc`)
    /// is never omitted ahead of slots 7 through 10 (`/dev/vdd` through `/dev/vdg`).
    #[must_use]
    pub const fn with_volume(self, volume: bool) -> Self {
        Self {
            volume,
            extra_volumes: if volume { self.extra_volumes } else { 0 },
            ..self
        }
    }

    /// This set with `count` (`0..=4`) extra dynamic data-volume slots declared.
    ///
    /// A non-zero count also enables slot 6 (`volume`) so the guest always enumerates
    /// `/dev/vdc` for the workspace volume and `/dev/vdd`..`/dev/vdg` for the extra slots.
    ///
    /// # Panics
    ///
    /// Panics if `count > EXTRA_VOLUME_SLOT_COUNT`. Use [`Self::try_with_extra_volumes`] for
    /// untrusted inputs.
    #[must_use]
    pub const fn with_extra_volumes(self, count: u8) -> Self {
        assert!(
            count as usize <= EXTRA_VOLUME_SLOT_COUNT,
            "extra volume slot count exceeds 4"
        );
        Self {
            volume: if count > 0 { true } else { self.volume },
            extra_volumes: count,
            ..self
        }
    }

    /// Fallible version of [`Self::with_extra_volumes`] returning `None` when `count > 4`.
    #[must_use]
    pub const fn try_with_extra_volumes(self, count: u8) -> Option<Self> {
        if count as usize > EXTRA_VOLUME_SLOT_COUNT {
            return None;
        }
        Some(self.with_extra_volumes(count))
    }

    /// Number of extra dynamic data-volume slots declared (`0..=4`).
    #[must_use]
    pub const fn extra_volumes(self) -> u8 {
        self.extra_volumes
    }

    /// Alias for [`Self::extra_volumes`].
    #[must_use]
    pub const fn extra_volume_count(self) -> u8 {
        self.extra_volumes
    }

    /// Whether this machine has the durable data volume.
    #[must_use]
    pub const fn volume(self) -> bool {
        self.volume
    }

    /// Whether this machine can be resized while it runs.
    #[must_use]
    pub const fn mem(self) -> bool {
        self.mem
    }

    /// Whether this machine has a private writable overlay.
    #[must_use]
    pub const fn overlay(self) -> bool {
        self.overlay
    }

    /// Whether this machine has a network device.
    #[must_use]
    pub const fn net(self) -> bool {
        self.net
    }

    /// Whether the slot is present in this machine.
    #[must_use]
    pub const fn has(self, slot: Slot) -> bool {
        match slot {
            Slot::Root | Slot::Vsock | Slot::Rng => true,
            Slot::Overlay => self.overlay,
            Slot::Net => self.net,
            Slot::Mem => self.mem,
            Slot::Volume => self.volume,
            Slot::ExtraVolume0 => self.extra_volumes >= 1,
            Slot::ExtraVolume1 => self.extra_volumes >= 2,
            Slot::ExtraVolume2 => self.extra_volumes >= 3,
            Slot::ExtraVolume3 => self.extra_volumes >= 4,
        }
    }

    /// Every present slot in table order.
    pub fn present(self) -> impl Iterator<Item = Slot> {
        Slot::ALL.into_iter().filter(move |slot| self.has(*slot))
    }
}

/// The kernel command-line fragment naming exactly the present devices.
///
/// An absent slot keeps its page and its interrupt reserved but is never declared, so the guest
/// never probes it and the addresses of the slots that remain do not move.
#[must_use]
pub fn kernel_command_line(devices: DeviceSet) -> String {
    devices
        .present()
        .map(Slot::command_line_entry)
        .collect::<Vec<_>>()
        .join(" ")
}
