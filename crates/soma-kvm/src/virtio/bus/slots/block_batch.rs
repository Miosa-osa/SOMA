//! Unlocked virtio-blk batch helpers on [`MmioBus`].

#[cfg(unix)]
use crate::virtio::{
    devices::{
        block::batch::{BlockBatch, ExecutedBlockBatch, complete_block_batch, pop_block_batch},
        service::{DeviceFault, ServiceError, ServiceReport},
    },
    guest_memory::GuestMemory,
    transport::violation::TransportViolation,
};

#[cfg(unix)]
use super::super::{MmioBus, Slot};

#[cfg(unix)]
impl MmioBus {
    /// Pops a bounded batch of file-backed virtio-blk requests so blocking disk I/O can run
    /// without holding `Mutex<MmioBus>`. Returns `Ok(None)` for non-block or non-file slots.
    ///
    /// # Errors
    /// Returns transport or queue errors; the transport is already marked on fatal faults.
    pub fn pop_block_batch<M: GuestMemory + ?Sized>(
        &mut self,
        slot: Slot,
        queue: u16,
        mem: &M,
        budget: u32,
    ) -> Result<Option<BlockBatch>, ServiceError> {
        if queue >= slot.queue_count() {
            return Err(ServiceError::Transport(
                TransportViolation::NotifyOutOfRange {
                    index: u64::from(queue),
                },
            ));
        }
        match slot {
            Slot::Root => pop_block_batch(&mut self.root, mem, budget),
            Slot::Overlay => match self.overlay.as_mut() {
                Some(overlay) => pop_block_batch(overlay, mem, budget),
                None => Ok(None),
            },
            Slot::Volume => match self.volume.as_mut() {
                Some(volume) => pop_block_batch(volume, mem, budget),
                None => Ok(None),
            },
            Slot::ExtraVolume0 | Slot::ExtraVolume1 | Slot::ExtraVolume2 | Slot::ExtraVolume3 => {
                match slot
                    .extra_volume_index()
                    .and_then(|index| self.extra_volumes[usize::from(index)].as_mut())
                {
                    Some(volume) => pop_block_batch(volume, mem, budget),
                    None => Ok(None),
                }
            }
            Slot::Net | Slot::Vsock | Slot::Rng | Slot::Mem => Ok(None),
        }
    }

    /// Commits completions from an unlocked `BlockBatch::execute` back to the slot transport.
    ///
    /// # Errors
    /// Returns transport or device fault errors; the transport is already marked on fatal faults.
    pub fn complete_block_batch<M: GuestMemory + ?Sized>(
        &mut self,
        slot: Slot,
        mem: &M,
        batch: Result<ExecutedBlockBatch, DeviceFault>,
    ) -> Result<ServiceReport, ServiceError> {
        match slot {
            Slot::Root => complete_block_batch(&mut self.root, mem, batch),
            Slot::Overlay => match self.overlay.as_mut() {
                Some(overlay) => complete_block_batch(overlay, mem, batch),
                None => Ok(ServiceReport::default()),
            },
            Slot::Volume => match self.volume.as_mut() {
                Some(volume) => complete_block_batch(volume, mem, batch),
                None => Ok(ServiceReport::default()),
            },
            Slot::ExtraVolume0 | Slot::ExtraVolume1 | Slot::ExtraVolume2 | Slot::ExtraVolume3 => {
                match slot
                    .extra_volume_index()
                    .and_then(|index| self.extra_volumes[usize::from(index)].as_mut())
                {
                    Some(volume) => complete_block_batch(volume, mem, batch),
                    None => Ok(ServiceReport::default()),
                }
            }
            Slot::Net | Slot::Vsock | Slot::Rng | Slot::Mem => Ok(ServiceReport::default()),
        }
    }
}
