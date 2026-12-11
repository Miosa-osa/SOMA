//! The hotplug region: an anonymous, lazily populated mapping of its own behind one extra KVM
//! memory slot, which the guest grows and shrinks through the memory device.
//!
//! The region is never part of boot RAM or the snapshot memory object. Which blocks are plugged
//! is the memory device's state, not this mapping's: the guest can address the whole slot, and
//! the device is what keeps it cooperative. What the host does own is the other direction. An
//! unplugged block is handed back through [`HotplugBacking`], which drops its pages at once, so
//! the host gets the memory back and a later plug reads zero.

use std::{io, sync::Arc};

use kvm_ioctls::VmFd;

use super::{
    super::error::{MachineError, Phase},
    RamMapping,
};
use crate::memory_layout::HotplugRegion;
use crate::virtio::RegionBacking;

/// The mapping behind the hotplug slot, shared by the device view and the backing.
pub struct HotplugRam {
    mapping: RamMapping,
    region: HotplugRegion,
}

impl HotplugRam {
    /// Maps the region empty: no host page is resident until the guest touches one.
    #[cfg(test)]
    pub(crate) fn map(region: HotplugRegion) -> Result<Self, MachineError> {
        Self::map_with_huge_pages(region, false)
    }

    /// Maps the region empty, opting into transparent huge pages when `huge_pages` is set and
    /// opting out (`MADV_NOHUGEPAGE`) otherwise so density-reclaimed sandboxes return 4 KiB pages.
    pub(crate) fn map_with_huge_pages(
        region: HotplugRegion,
        huge_pages: bool,
    ) -> Result<Self, MachineError> {
        let length = usize::try_from(region.size)
            .map_err(|_| MachineError::invalid(Phase::MapMemory, "hotplug size exceeds usize"))?;
        let mapping = RamMapping::anonymous(length, Phase::MapMemory)?;
        if huge_pages {
            mapping.huge_pages();
        } else {
            mapping.no_huge_pages();
        }
        Ok(Self { mapping, region })
    }

    /// Registers the whole region as its own KVM memory slot.
    pub(crate) fn register(&self, vm: &VmFd) -> Result<(), MachineError> {
        self.mapping
            .register_range(vm, &self.region.ram_region(), Phase::RegisterMemory)
    }

    /// The region's geometry, which is all a snapshot records about it.
    #[must_use]
    pub const fn region(&self) -> HotplugRegion {
        self.region
    }

    /// Reads bytes at a guest-physical address inside the region.
    pub(crate) fn read(&self, address: u64, buf: &mut [u8]) -> bool {
        let length = u64::try_from(buf.len()).unwrap_or(u64::MAX);
        self.region
            .contains(address, length)
            .then(|| self.region.offset_of(address))
            .flatten()
            .is_some_and(|offset| self.mapping.read(offset, buf))
    }

    /// Writes bytes at a guest-physical address inside the region.
    pub(crate) fn write(&self, address: u64, bytes: &[u8]) -> bool {
        let length = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
        self.region
            .contains(address, length)
            .then(|| self.region.offset_of(address))
            .flatten()
            .is_some_and(|offset| self.mapping.write(offset, bytes))
    }

    /// Returns a bounds-checked raw pointer to `[address, address + len)` inside the hotplug map.
    pub(crate) fn raw_ptr_at(&self, address: u64, len: usize) -> Option<*mut u8> {
        let length = u64::try_from(len).ok()?;
        let offset = self
            .region
            .contains(address, length)
            .then(|| self.region.offset_of(address))
            .flatten()?;
        self.mapping.raw_ptr_at(offset, len)
    }

    /// Host memory the region currently holds, in bytes.
    ///
    /// # Errors
    ///
    /// Returns the host failure of the residency query.
    pub fn resident_bytes(&self) -> io::Result<u64> {
        self.mapping.resident_bytes().map_err(io::Error::other)
    }

    /// The mapping's host address, for tests that read its kernel flags.
    #[cfg(test)]
    fn host_address(&self) -> u64 {
        self.mapping.host_address().unwrap()
    }
}

/// Hands unplugged blocks back to the host.
pub struct HotplugBacking {
    ram: Arc<HotplugRam>,
}

impl HotplugBacking {
    pub(crate) const fn new(ram: Arc<HotplugRam>) -> Self {
        Self { ram }
    }

    /// Host memory the region currently holds, in bytes, for the host's accounting.
    ///
    /// # Errors
    ///
    /// Returns the host failure of the residency query.
    pub fn resident_bytes(&self) -> io::Result<u64> {
        self.ram.resident_bytes()
    }
}

impl RegionBacking for HotplugBacking {
    /// The anonymous NORESERVE mapping is usable as soon as it exists, so a valid plug has nothing
    /// to do; an unaligned, empty, or out-of-range one is refused so the device never promises a
    /// block the host does not have.
    fn plug(&mut self, offset: u64, len: u64) -> io::Result<()> {
        let page = crate::memory_layout::PAGE_SIZE;
        let in_region = offset
            .checked_add(len)
            .is_some_and(|end| end <= self.ram.region.size);
        if len == 0 || !offset.is_multiple_of(page) || !len.is_multiple_of(page) || !in_region {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "plug range is not whole pages inside the region",
            ));
        }
        Ok(())
    }

    fn discard(&mut self, offset: u64, len: u64) -> io::Result<()> {
        let count = usize::try_from(len)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "discard length"))?;
        self.ram
            .mapping
            .discard(offset, count)
            .map_err(io::Error::other)
    }
}

#[cfg(test)]
mod tests;
