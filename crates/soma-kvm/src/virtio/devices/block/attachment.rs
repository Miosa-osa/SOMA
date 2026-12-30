//! Putting the real store behind a device that was built against a declared shape.
//!
//! A prepared worker builds its overlay device before it is allowed to hold the private head
//! that device will serve, so the head arrives afterwards and this is where it lands. The
//! replacement is checked against the shape the guest was already told, because a device that
//! changed its own capacity underneath a running guest would be lying about itself.

use super::{
    BlockBackend, BlockConfigError, BlockDevice, BlockRole, EXTRA_VOLUME_PLACEHOLDER_BYTES,
    SECTOR_SIZE,
};

impl BlockDevice {
    /// Flushes and relinquishes the durable volume while retaining its device geometry.
    #[cfg(any(all(test, unix), all(target_os = "linux", target_arch = "x86_64")))]
    pub(crate) fn release_volume(&mut self) -> Result<(), super::backend::BackendError> {
        if self.role != BlockRole::DurableVolume {
            return Err(super::backend::BackendError::OutOfRange);
        }
        if !self.placeholder {
            self.backend.sync_durable()?;
            self.backend = Box::new(super::backend::Detached::new(
                self.capacity_sectors * SECTOR_SIZE,
                false,
            ));
            self.placeholder = true;
            self.reset_epoch = self.reset_epoch.wrapping_add(1);
        }
        Ok(())
    }

    /// Attaches a dynamic account data volume behind an unattached [`BlockRole::ExtraVolume`]
    /// slot, updating its advertised capacity to match `backend`.
    ///
    /// Both read-write and read-only backends are accepted without changing the virtio transport
    /// feature mask. Callers must signal a virtio configuration change after attaching so a
    /// running guest refreshes its block-device capacity.
    ///
    /// # Errors
    ///
    /// Returns [`BlockConfigError::RoleMismatch`] for non-extra roles,
    /// [`BlockConfigError::AlreadyAttached`] when a volume is already attached to this slot, and
    /// [`BlockConfigError::InvalidCapacity`] when `backend` is empty or misaligned to `blk_size`.
    pub fn attach_extra_volume(
        &mut self,
        backend: Box<dyn BlockBackend + Send>,
    ) -> Result<(), BlockConfigError> {
        if self.role != BlockRole::ExtraVolume {
            return Err(BlockConfigError::RoleMismatch);
        }
        if !self.placeholder {
            return Err(BlockConfigError::AlreadyAttached);
        }
        let capacity_bytes = backend.capacity_bytes();
        if capacity_bytes == 0 || !capacity_bytes.is_multiple_of(u64::from(self.blk_size)) {
            return Err(BlockConfigError::InvalidCapacity { capacity_bytes });
        }
        self.capacity_sectors = capacity_bytes / SECTOR_SIZE;
        self.backend = backend;
        self.placeholder = false;
        self.reset_epoch = self.reset_epoch.wrapping_add(1);
        Ok(())
    }

    /// Flushes (when writable) and relinquishes an attached [`BlockRole::ExtraVolume`], restoring
    /// the 4 KiB read-only zero placeholder and bumping `reset_epoch`.
    ///
    /// If flushing a writable backing store fails, the store remains attached so no writes are
    /// silently dropped. Idempotent when the slot is already on its placeholder.
    ///
    /// # Errors
    ///
    /// Returns [`super::backend::BackendError::OutOfRange`] for non-extra roles, or forwards the
    /// durable flush failure.
    pub fn release_extra_volume(&mut self) -> Result<(), super::backend::BackendError> {
        if self.role != BlockRole::ExtraVolume {
            return Err(super::backend::BackendError::OutOfRange);
        }
        if !self.placeholder {
            if !self.backend.read_only() {
                self.backend.sync_durable()?;
            }
            let sectors = usize::try_from(EXTRA_VOLUME_PLACEHOLDER_BYTES / SECTOR_SIZE)
                .map_err(|_| super::backend::BackendError::OutOfRange)?;
            self.backend = Box::new(super::backend::MemoryBackend::zeroed(sectors, true));
            self.capacity_sectors = EXTRA_VOLUME_PLACEHOLDER_BYTES / SECTOR_SIZE;
            self.placeholder = true;
            self.reset_epoch = self.reset_epoch.wrapping_add(1);
        }
        Ok(())
    }

    /// Puts the real store behind a device that was built against a declared shape.
    ///
    /// A prepared worker builds this device before it may hold a private disk head, so the head
    /// arrives afterwards and this is where it lands. The replacement must have exactly the shape
    /// the device was built with: the guest has been told a capacity and a writability, and a
    /// store that disagrees with either would make the device lie about itself. Nothing else
    /// about the device changes, so a restored device stays restored across the attachment.
    ///
    /// # Errors
    ///
    /// Returns [`BlockConfigError::AttachedShapeDiffers`] when the store's capacity or
    /// writability is not the one the device was built for.
    pub fn attach(
        &mut self,
        backend: Box<dyn BlockBackend + Send>,
    ) -> Result<(), BlockConfigError> {
        if self.role == BlockRole::ExtraVolume {
            return Err(BlockConfigError::RoleMismatch);
        }
        if backend.read_only() != self.role.read_only() {
            return Err(BlockConfigError::RoleMismatch);
        }
        if backend.capacity_bytes() != self.capacity_sectors * SECTOR_SIZE {
            return Err(BlockConfigError::AttachedShapeDiffers);
        }
        // Attaching cannot displace a volume the guest may have written to. A separately
        // confirmed release must return the slot to its placeholder first.
        if self.role == BlockRole::DurableVolume && !self.placeholder {
            return Err(BlockConfigError::AlreadyAttached);
        }
        self.backend = backend;
        self.placeholder = false;
        self.reset_epoch = self.reset_epoch.wrapping_add(1);
        Ok(())
    }
}
