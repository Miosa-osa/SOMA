//! Building one block device and giving it the store it serves.
//!
//! A device is built against a store's shape rather than against a particular store, because a
//! prepared worker builds its overlay slot before it is allowed to hold the private head that
//! slot will serve. Construction therefore fixes the geometry the guest is told, and attachment
//! puts a store of exactly that geometry behind it.

use super::{
    BLOCK_SERIAL_LEN, BlockBackend, BlockConfigError, BlockCounters, BlockDevice, BlockRole,
    EXTRA_VOLUME_PLACEHOLDER_BYTES, SECTOR_SIZE, TransferShape,
};

impl BlockDevice {
    /// Binds a backend to a role, advertising the transfer shape the machine chose.
    ///
    /// # Errors
    /// Rejects a role/backend mismatch, a bad block size, or a bad capacity.
    pub fn new(
        role: BlockRole,
        backend: Box<dyn BlockBackend + Send>,
        blk_size: u32,
        serial: [u8; BLOCK_SERIAL_LEN],
        transfer: TransferShape,
    ) -> Result<Self, BlockConfigError> {
        if role != BlockRole::ExtraVolume && backend.read_only() != role.read_only() {
            return Err(BlockConfigError::RoleMismatch);
        }
        if !blk_size.is_power_of_two() || !(512..=4096).contains(&blk_size) {
            return Err(BlockConfigError::InvalidBlockSize { blk_size });
        }
        let capacity_bytes = backend.capacity_bytes();
        if capacity_bytes == 0 || !capacity_bytes.is_multiple_of(u64::from(blk_size)) {
            return Err(BlockConfigError::InvalidCapacity { capacity_bytes });
        }
        Ok(Self {
            role,
            transfer,
            backend,
            // Durable and extra volumes are born on placeholders so neither capture nor restore
            // reads tenant data through them; live stores arrive only through `attach` or
            // `attach_extra_volume`.
            placeholder: matches!(role, BlockRole::DurableVolume | BlockRole::ExtraVolume),
            blk_size,
            capacity_sectors: capacity_bytes / SECTOR_SIZE,
            serial,
            activated: false,
            reset_epoch: 0,
            counters: BlockCounters::default(),
            scratch: Vec::new(),
            #[cfg(unix)]
            ranges: Vec::new(),
        })
    }

    /// Builds an unattached extra data-volume device over a 4 KiB read-only zero placeholder.
    ///
    /// Reads return zeroes cleanly during guest probing (`virtio_blk` partition scan, `blkid`),
    /// while writes fail closed with `VIRTIO_BLK_S_IOERR` until [`Self::attach_extra_volume`]
    /// swaps in a live backing store.
    ///
    /// # Errors
    /// Never fails for valid constants; propagates [`BlockConfigError`] if construction fails.
    pub fn extra_volume_placeholder(
        serial: [u8; BLOCK_SERIAL_LEN],
        transfer: TransferShape,
    ) -> Result<Self, BlockConfigError> {
        let sectors =
            usize::try_from(EXTRA_VOLUME_PLACEHOLDER_BYTES / SECTOR_SIZE).map_err(|_| {
                BlockConfigError::InvalidCapacity {
                    capacity_bytes: EXTRA_VOLUME_PLACEHOLDER_BYTES,
                }
            })?;
        Self::new(
            BlockRole::ExtraVolume,
            Box::new(super::backend::MemoryBackend::zeroed(sectors, true)),
            4096,
            serial,
            transfer,
        )
    }
}
