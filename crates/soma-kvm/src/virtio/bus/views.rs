//! Per-slot transport accessors and extra-volume attachment status on [`MmioBus`].

use crate::virtio::devices::block::BlockDevice;
use crate::virtio::devices::mem::MemDevice;
use crate::virtio::devices::net::NetDevice;
use crate::virtio::devices::rng::RngDevice;
use crate::virtio::devices::vsock::VsockDevice;
use crate::virtio::transport::MmioTransport;

use super::MmioBus;

impl MmioBus {
    #[must_use]
    pub const fn root(&self) -> &MmioTransport<BlockDevice> {
        &self.root
    }

    #[must_use]
    pub const fn overlay(&self) -> Option<&MmioTransport<BlockDevice>> {
        self.overlay.as_ref()
    }

    #[must_use]
    pub const fn net(&self) -> Option<&MmioTransport<NetDevice>> {
        self.net.as_ref()
    }

    pub const fn net_mut(&mut self) -> Option<&mut MmioTransport<NetDevice>> {
        self.net.as_mut()
    }

    #[must_use]
    pub const fn vsock(&self) -> &MmioTransport<VsockDevice> {
        &self.vsock
    }

    pub const fn vsock_mut(&mut self) -> &mut MmioTransport<VsockDevice> {
        &mut self.vsock
    }

    /// The private overlay, so a claimed worker can be given the disk head it was built without.
    pub const fn overlay_mut(&mut self) -> Option<&mut MmioTransport<BlockDevice>> {
        self.overlay.as_mut()
    }

    /// The durable data volume of ADR 0053 Step A, present only on a persistent Generation.
    #[must_use]
    pub const fn volume(&self) -> Option<&MmioTransport<BlockDevice>> {
        self.volume.as_ref()
    }

    /// The durable data volume, so a launch can bind the real file over the placeholder.
    pub const fn volume_mut(&mut self) -> Option<&mut MmioTransport<BlockDevice>> {
        self.volume.as_mut()
    }

    /// One extra dynamic data-volume transport by zero-based `index` (`0..4`).
    #[must_use]
    pub fn extra_volume(&self, index: u8) -> Option<&MmioTransport<BlockDevice>> {
        self.extra_volumes.get(usize::from(index))?.as_ref()
    }

    /// Mutable access to one extra dynamic data-volume transport by zero-based `index` (`0..4`).
    pub fn extra_volume_mut(&mut self, index: u8) -> Option<&mut MmioTransport<BlockDevice>> {
        self.extra_volumes.get_mut(usize::from(index))?.as_mut()
    }

    /// Bitmask of extra data-volume slots (`0..4`) currently serving a live backing file.
    #[must_use]
    pub fn extra_volume_attached_mask(&self) -> u8 {
        let mut mask = 0_u8;
        for (index, slot) in self.extra_volumes.iter().enumerate() {
            if slot
                .as_ref()
                .is_some_and(|transport| !transport.device().is_placeholder())
            {
                mask |= 1_u8 << index;
            }
        }
        mask
    }

    /// Whether any extra data-volume slot is currently serving a live backing file.
    #[must_use]
    pub fn any_extra_volume_attached(&self) -> bool {
        self.extra_volume_attached_mask() != 0
    }

    #[must_use]
    pub const fn rng(&self) -> &MmioTransport<RngDevice> {
        &self.rng
    }

    /// The memory device's transport, when the machine can be resized.
    #[must_use]
    pub const fn mem(&self) -> Option<&MmioTransport<MemDevice>> {
        self.mem.as_ref()
    }

    /// The memory device's transport, so the host can raise or lower the requested size and
    /// signal the configuration change.
    pub const fn mem_mut(&mut self) -> Option<&mut MmioTransport<MemDevice>> {
        self.mem.as_mut()
    }
}
