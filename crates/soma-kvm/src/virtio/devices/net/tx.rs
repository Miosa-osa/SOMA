//! Transmit-queue handling for [`super::NetDevice`].

use crate::virtio::devices::segments::read_readable;
use crate::virtio::devices::service::{ChainHandler, DeviceFault};
use crate::virtio::guest_memory::GuestMemory;
use crate::virtio::queue::chain::{ChainLimits, DescriptorChain};

use super::frame::{VIRTIO_NET_HDR_LEN, validate_tx_for};
use super::{NET_TX_QUEUE, NetDevice};

impl ChainHandler for NetDevice {
    fn chain_limits(&self, queue: u16) -> ChainLimits {
        if queue == NET_TX_QUEUE {
            self.offloads.tx_limits()
        } else {
            self.offloads.rx_limits()
        }
    }

    /// Transmit only; receive buffers are consumed by [`super::rx::deliver_rx`].
    fn handle_chain<M: GuestMemory + ?Sized>(
        &mut self,
        queue: u16,
        chain: &DescriptorChain,
        mem: &M,
    ) -> Result<u32, DeviceFault> {
        if queue != NET_TX_QUEUE {
            return Err(DeviceFault::Protocol);
        }
        let Ok((hdr, frame_len)) = validate_tx_for(mem, chain, self.negotiated_features) else {
            return Ok(self.drop_tx());
        };
        if !self.link_up {
            return Ok(self.drop_tx());
        }
        let vnet_hdr = self.backend.has_vnet_hdr();
        if !vnet_hdr && hdr.has_offload() {
            return Ok(self.drop_tx());
        }
        let (skip, copy_len) = if vnet_hdr {
            (0_u64, VIRTIO_NET_HDR_LEN + frame_len)
        } else {
            let skip = u64::try_from(VIRTIO_NET_HDR_LEN).map_err(|_| DeviceFault::Protocol)?;
            (skip, frame_len)
        };
        if self.tx_scratch.len() < copy_len {
            self.tx_scratch.resize(copy_len, 0);
        }
        if read_readable(mem, chain, skip, &mut self.tx_scratch[..copy_len])? != copy_len {
            return Err(DeviceFault::Protocol);
        }
        if vnet_hdr {
            // The guest can rewrite its header between the validating read and this copy, so
            // the backend is handed the validated header, never the second fetch.
            self.tx_scratch[..VIRTIO_NET_HDR_LEN].copy_from_slice(&hdr.to_bytes());
        }
        match self.backend.transmit(&self.tx_scratch[..copy_len]) {
            Ok(()) => {
                self.counters.tx_ok = self.counters.tx_ok.saturating_add(1);
                Ok(0)
            }
            Err(_) => Ok(self.drop_tx()),
        }
    }
}
