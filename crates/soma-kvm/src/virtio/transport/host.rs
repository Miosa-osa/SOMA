//! Host-side (device thread) operations on [`MmioTransport`]: completing used
//! chains, raising interrupt status, and requesting a device reset.

use crate::virtio::device::VirtioDevice;
use crate::virtio::guest_memory::GuestMemory;
use crate::virtio::queue::chain::DescriptorChain;
use crate::virtio::transport::status::STATUS_DEVICE_NEEDS_RESET;
use crate::virtio::transport::violation::TransportViolation;
use crate::virtio::transport::{INTERRUPT_CONFIG_CHANGE, INTERRUPT_USED_BUFFER, MmioTransport};

impl<D: VirtioDevice> MmioTransport<D> {
    /// Publishes a used chain, raises the used-buffer status, and reports
    /// whether the caller must signal the device interrupt.
    ///
    /// # Errors
    /// Rejects work while inactive and forwards queue violations.
    pub fn complete_used<M: GuestMemory + ?Sized>(
        &mut self,
        index: u16,
        mem: &M,
        chain: &DescriptorChain,
        len: u32,
    ) -> Result<bool, TransportViolation> {
        self.complete_used_deferred(index, mem, chain, len)?;
        self.finish_used_batch(index, mem)
    }

    /// Publishes a used chain and raises the used-buffer status without checking
    /// `avail->flags` yet, so a batch loop can issue one `SeqCst` notification check via
    /// [`Self::finish_used_batch`] after publishing all chains in the pass.
    ///
    /// # Errors
    /// Rejects work while inactive and forwards queue violations.
    pub fn complete_used_deferred<M: GuestMemory + ?Sized>(
        &mut self,
        index: u16,
        mem: &M,
        chain: &DescriptorChain,
        len: u32,
    ) -> Result<(), TransportViolation> {
        if !self.is_active() {
            return Err(self.record(TransportViolation::NotifyBeforeDriverOk));
        }
        let Some(queue) = self.queues.get_mut(usize::from(index)) else {
            return Err(self.record(TransportViolation::NotifyOutOfRange {
                index: u64::from(index),
            }));
        };
        queue
            .add_used(mem, chain, len)
            .map_err(|violation| self.record(violation.into()))?;
        self.interrupt_status |= INTERRUPT_USED_BUFFER;
        Ok(())
    }

    /// Issues the `VirtIO` 1.2 section 2.7.13.2 notification barrier once for a batch of
    /// chains published with [`Self::complete_used_deferred`].
    ///
    /// # Errors
    /// Rejects work while inactive and forwards queue violations.
    pub fn finish_used_batch<M: GuestMemory + ?Sized>(
        &mut self,
        index: u16,
        mem: &M,
    ) -> Result<bool, TransportViolation> {
        if !self.is_active() {
            return Err(self.record(TransportViolation::NotifyBeforeDriverOk));
        }
        let Some(queue) = self.queues.get_mut(usize::from(index)) else {
            return Err(self.record(TransportViolation::NotifyOutOfRange {
                index: u64::from(index),
            }));
        };
        queue
            .needs_notification(mem)
            .map_err(|violation| self.record(violation.into()))
    }

    /// Bumps the configuration generation and raises the config-change status.
    pub const fn signal_config_change(&mut self) {
        self.config_generation = self.config_generation.wrapping_add(1);
        self.interrupt_status |= INTERRUPT_CONFIG_CHANGE;
    }

    /// Marks the device as needing a reset and stops all queue work.
    pub fn set_needs_reset(&mut self) {
        self.status = self.status.with(STATUS_DEVICE_NEEDS_RESET);
        for queue in &mut self.queues {
            queue.deactivate();
        }
    }
}
