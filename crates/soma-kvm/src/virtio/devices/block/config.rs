//! Why a block device could not be constructed or given the store it serves.
//!
//! A durable volume can be assigned to a placeholder slot. Replacing an assigned volume
//! requires a separate release.

use std::fmt;

use super::{TransferShape, VIRTIO_BLK_F_BLK_SIZE, VIRTIO_BLK_F_FLUSH, VIRTIO_BLK_F_RO};
use crate::virtio::device::VIRTIO_F_VERSION_1;

/// Placeholder capacity (in bytes) of an unattached extra data-volume slot (`4 KiB`, 8 sectors).
pub const EXTRA_VOLUME_PLACEHOLDER_BYTES: u64 = 4096;

/// Which block device role this model plays.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BlockRole {
    /// Slot 0: read-only EROFS root.
    ImmutableRoot,
    /// Slot 1: private writable ext4 overlay.
    PrivateOverlay,
    /// Slot 6: the durable data volume of ADR 0053 Step A, writable but not ephemeral.
    DurableVolume,
    /// Slots 7 through 10: dynamic account data volumes with live capacity refresh.
    ExtraVolume,
}

impl BlockRole {
    /// Exact feature allowlist for the role, under a device of the given transfer shape.
    #[must_use]
    pub const fn features(self, transfer: TransferShape) -> u64 {
        let role = match self {
            Self::ImmutableRoot => VIRTIO_F_VERSION_1 | VIRTIO_BLK_F_RO | VIRTIO_BLK_F_BLK_SIZE,
            Self::PrivateOverlay | Self::DurableVolume | Self::ExtraVolume => {
                VIRTIO_F_VERSION_1 | VIRTIO_BLK_F_BLK_SIZE | VIRTIO_BLK_F_FLUSH
            }
        };
        role | transfer.features()
    }

    pub(super) const fn read_only(self) -> bool {
        matches!(self, Self::ImmutableRoot)
    }
}

/// Saturating counters; never guest bytes.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct BlockCounters {
    pub ok: u32,
    pub io_error: u32,
    /// The writes and flushes among `io_error`, each of which may have cost the guest data.
    pub lost_writes: u32,
    pub unsupported: u32,
    pub malformed: u32,
}

/// Why a block device could not be constructed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BlockConfigError {
    /// The backend's writability disagrees with the role.
    RoleMismatch,
    /// The logical block size is not a power of two in `512..=4096`.
    InvalidBlockSize { blk_size: u32 },
    /// The capacity is zero or not a multiple of the block size.
    InvalidCapacity { capacity_bytes: u64 },
    /// An attached store does not have the shape the device was built for.
    ///
    /// The guest has already been told the device's capacity, so a store of a different size
    /// cannot be substituted for the one the device was built against.
    AttachedShapeDiffers,
    /// A live store was offered to a device that already serves one.
    ///
    /// A durable volume must be released before a new store can be assigned to the slot.
    AlreadyAttached,
    /// A durable volume is still backed by its placeholder where its data should be.
    ///
    /// A guest that ran on this device would read an empty disk where its files belong, so the
    /// machine refuses to run and a capture refuses to publish it.
    PlaceholderSwapMissing,
}

impl fmt::Display for BlockConfigError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "block device rejected: {self:?}")
    }
}

impl std::error::Error for BlockConfigError {}
