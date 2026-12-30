//! Live swap of extra dynamic data-volume slots (`7..=10`, `/dev/vdd..vdg`) while paused.

use std::fs::File;

use crate::{
    virtio::{EXTRA_VOLUME_SLOT_COUNT, FileBackend},
    x86_64::error::{MachineError, MachineErrorKind, Phase},
};

use super::SandboxMachine;

impl SandboxMachine {
    /// Attaches or releases one extra data-volume slot (`slot_index` in `0..4`) while paused,
    /// raising `VIRTIO_MMIO_INT_CONFIG` so the guest refreshes device capacity upon resume.
    ///
    /// Pass `Some((file, read_only))` to attach a locked backing file over the 4 KiB placeholder,
    /// or `None` to flush (when writable) and restore the 4 KiB read-only placeholder. After
    /// resuming the machine, call [`Self::wake_devices`] (which [`Self::resume`] also invokes) so
    /// the device thread signals the slot's irqfd.
    ///
    /// # Errors
    ///
    /// Refuses a running machine, an out-of-range or undeclared slot, pending disk I/O, an
    /// already-attached slot on attach, a misaligned/empty backing file, or a flush failure on
    /// detach (leaving the departing volume attached).
    pub fn set_paused_extra_volume(
        &self,
        slot_index: u8,
        backing: Option<(File, bool)>,
    ) -> Result<(), MachineError> {
        if usize::from(slot_index) >= EXTRA_VOLUME_SLOT_COUNT {
            return Err(extra_volume_error("extra volume slot index out of range"));
        }
        let backend = backing
            .map(|(file, read_only)| FileBackend::new(file, read_only))
            .transpose()
            .map_err(|error| MachineError::io(Phase::Devices, &error))?;
        self.with_paused(|mut paused| {
            let transport = paused
                .bus
                .extra_volume_mut(slot_index)
                .ok_or_else(|| extra_volume_error("the sandbox has no extra volume slot"))?;
            if let Some((queue, _)) = transport.queue_and_device_mut(0)
                && queue.is_ready()
                && queue.pending(&paused.memory).map_err(|_| {
                    extra_volume_error("the extra volume queue could not be checked")
                })? != 0
            {
                return Err(extra_volume_error(
                    "the extra volume queue still has pending I/O",
                ));
            }
            let changed = if let Some(backend) = backend {
                transport
                    .device_mut()
                    .attach_extra_volume(Box::new(backend))
                    .map_err(|error| {
                        MachineError::new(Phase::Devices, MachineErrorKind::Block(error))
                    })?;
                true
            } else {
                let was_attached = !transport.device().is_placeholder();
                transport
                    .device_mut()
                    .release_extra_volume()
                    .map_err(|_| extra_volume_error("the extra volume could not be flushed"))?;
                was_attached
            };
            if changed {
                transport.signal_config_change();
            }
            Ok(())
        })
        .ok_or_else(|| extra_volume_error("the sandbox is not paused"))?
    }

    /// Convenience wrapper around [`Self::set_paused_extra_volume`] that detaches `slot_index`
    /// back to its 4 KiB read-only placeholder and signals a virtio configuration change.
    ///
    /// # Errors
    ///
    /// As [`Self::set_paused_extra_volume`].
    pub fn clear_paused_extra_volume(&self, slot_index: u8) -> Result<(), MachineError> {
        self.set_paused_extra_volume(slot_index, None)
    }

    /// Number of extra data-volume slots declared by this sandbox's bus (`0..=4`).
    #[must_use]
    pub fn extra_volume_slot_count(&self) -> u8 {
        self.shared.lock().device_set().extra_volumes()
    }

    /// Bitmask of extra data-volume slots (`0..4`) currently serving a live backing file.
    #[must_use]
    pub fn extra_volume_attached_mask(&self) -> u8 {
        self.shared.lock().extra_volume_attached_mask()
    }

    /// Whether any extra data-volume slot is currently serving a live backing file.
    #[must_use]
    pub fn any_extra_volume_attached(&self) -> bool {
        self.shared.lock().any_extra_volume_attached()
    }
}

fn extra_volume_error(message: &'static str) -> MachineError {
    MachineError::invalid(Phase::Devices, message)
}
