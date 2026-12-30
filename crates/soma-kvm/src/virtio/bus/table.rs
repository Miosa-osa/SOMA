//! The device table: one 4 KiB page and one GSI per slot, from the minimal device surface.
//! Every address, interrupt, identifier, and the kernel command-line fragment derive from this
//! single table.
//!
//! The eleven slots are the maximum a machine may expose, not the minimum it must. Four of the
//! original seven carry a capability rather than the ability to run at all (overlay, network,
//! memory, durable volume), and slots 7 through 10 carry up to four dynamic account data volumes.
//! A [`DeviceSet`] says which optional slots a Generation declared, and everything downstream,
//! meaning which device models are built, which pages the guest is told about, and which
//! contract digest the snapshot binds, is derived from it.

use crate::virtio::transport::registers::{MMIO_PAGE_SIZE, REG_QUEUE_NOTIFY};

/// First byte of the MMIO window; above the 3 GiB RAM ceiling.
pub const MMIO_WINDOW_BASE: u64 = 0xd000_0000;
/// Number of device slots.
pub const SLOT_COUNT: usize = 11;
/// Number of optional extra data-volume slots (`Slot::ExtraVolume0..=ExtraVolume3`).
pub const EXTRA_VOLUME_SLOT_COUNT: usize = 4;
/// Table index of the first extra data-volume slot.
pub const FIRST_EXTRA_VOLUME_SLOT: u8 = 7;
/// GSI of slot 0; slots use consecutive edge-triggered routes.
pub const FIRST_GSI: u32 = 5;

/// One of the eleven fixed device slots.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, PartialOrd, Ord)]
pub enum Slot {
    /// Immutable EROFS root block device.
    Root = 0,
    /// Private writable overlay block device.
    Overlay = 1,
    /// Network device.
    Net = 2,
    /// Vsock control device.
    Vsock = 3,
    /// Entropy device.
    Rng = 4,
    /// Memory device, present only on a machine declared resizable.
    Mem = 5,
    /// Durable data volume, present only on a Generation compiled under policy 4 that
    /// declares persistence. Its page follows the memory device's, so no earlier slot moves.
    Volume = 6,
    /// Extra dynamic data volume 0 (`/dev/vdd`, GSI 12).
    ExtraVolume0 = 7,
    /// Extra dynamic data volume 1 (`/dev/vde`, GSI 13).
    ExtraVolume1 = 8,
    /// Extra dynamic data volume 2 (`/dev/vdf`, GSI 14).
    ExtraVolume2 = 9,
    /// Extra dynamic data volume 3 (`/dev/vdg`, GSI 15).
    ExtraVolume3 = 10,
}

impl Slot {
    /// Every slot in table order.
    pub const ALL: [Self; SLOT_COUNT] = [
        Self::Root,
        Self::Overlay,
        Self::Net,
        Self::Vsock,
        Self::Rng,
        Self::Mem,
        Self::Volume,
        Self::ExtraVolume0,
        Self::ExtraVolume1,
        Self::ExtraVolume2,
        Self::ExtraVolume3,
    ];

    /// The four extra dynamic data-volume slots in table order.
    pub const EXTRA_VOLUMES: [Self; EXTRA_VOLUME_SLOT_COUNT] = [
        Self::ExtraVolume0,
        Self::ExtraVolume1,
        Self::ExtraVolume2,
        Self::ExtraVolume3,
    ];

    /// Returns the extra data-volume slot for zero-based `index` (`0..4`).
    #[must_use]
    pub const fn extra_volume(index: u8) -> Option<Self> {
        match index {
            0 => Some(Self::ExtraVolume0),
            1 => Some(Self::ExtraVolume1),
            2 => Some(Self::ExtraVolume2),
            3 => Some(Self::ExtraVolume3),
            _ => None,
        }
    }

    /// Returns the zero-based extra data-volume index (`0..4`), if this slot is one.
    #[must_use]
    pub const fn extra_volume_index(self) -> Option<u8> {
        match self {
            Self::ExtraVolume0 => Some(0),
            Self::ExtraVolume1 => Some(1),
            Self::ExtraVolume2 => Some(2),
            Self::ExtraVolume3 => Some(3),
            _ => None,
        }
    }

    /// Whether this slot is one of the extra dynamic data-volume slots (`7..=10`).
    #[must_use]
    pub const fn is_extra_volume(self) -> bool {
        self.extra_volume_index().is_some()
    }

    /// Whether this slot carries a virtio-blk device.
    #[must_use]
    pub const fn is_block(self) -> bool {
        matches!(
            self,
            Self::Root
                | Self::Overlay
                | Self::Volume
                | Self::ExtraVolume0
                | Self::ExtraVolume1
                | Self::ExtraVolume2
                | Self::ExtraVolume3
        )
    }

    /// Table index.
    #[must_use]
    pub const fn index(self) -> u8 {
        self as u8
    }

    /// First byte of the slot's page.
    #[must_use]
    pub const fn base(self) -> u64 {
        MMIO_WINDOW_BASE + MMIO_PAGE_SIZE * (self as u64)
    }

    /// Last byte of the slot's page, inclusive.
    #[must_use]
    pub const fn end(self) -> u64 {
        self.base() + MMIO_PAGE_SIZE - 1
    }

    /// The guest-physical address of the slot's `QueueNotify` register.
    #[must_use]
    pub const fn notify_addr(self) -> u64 {
        self.base() + REG_QUEUE_NOTIFY
    }

    /// Dedicated interrupt line.
    #[must_use]
    pub const fn gsi(self) -> u32 {
        FIRST_GSI + (self as u32)
    }

    /// Virtio device identifier the slot must report.
    #[must_use]
    pub const fn device_id(self) -> u32 {
        match self {
            Self::Root
            | Self::Overlay
            | Self::Volume
            | Self::ExtraVolume0
            | Self::ExtraVolume1
            | Self::ExtraVolume2
            | Self::ExtraVolume3 => 2,
            Self::Net => 1,
            Self::Vsock => 19,
            Self::Rng => 4,
            Self::Mem => 24,
        }
    }

    /// Fixed queue count.
    #[must_use]
    pub const fn queue_count(self) -> u16 {
        match self {
            Self::Root
            | Self::Overlay
            | Self::Rng
            | Self::Mem
            | Self::Volume
            | Self::ExtraVolume0
            | Self::ExtraVolume1
            | Self::ExtraVolume2
            | Self::ExtraVolume3 => 1,
            Self::Net => 2,
            Self::Vsock => 3,
        }
    }

    /// Resolves a guest-physical address to a slot and page offset.
    #[must_use]
    pub fn from_gpa(gpa: u64) -> Option<(Self, u64)> {
        let relative = gpa.checked_sub(MMIO_WINDOW_BASE)?;
        let index = relative / MMIO_PAGE_SIZE;
        let slot = Self::ALL.get(usize::try_from(index).ok()?)?;
        Some((*slot, relative % MMIO_PAGE_SIZE))
    }

    /// The `virtio_mmio.device=` declaration for this slot.
    #[must_use]
    pub fn command_line_entry(self) -> String {
        format!(
            "virtio_mmio.device=4K@{:#x}:{}:{}",
            self.base(),
            self.gsi(),
            self.index()
        )
    }
}

pub use super::device_set::{DeviceSet, kernel_command_line};
