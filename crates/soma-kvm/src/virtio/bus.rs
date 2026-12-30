//! The MMIO bus: checked interval dispatch over the eleven fixed transports.
//!
//! The bus owns the transports and routes reads, writes, notifications,
//! inbound delivery, and snapshot records by slot. It performs no KVM call;
//! ioeventfd and irqfd registration are the [`NotifySource`] and
//! [`IrqSink`] seams the machine layer implements.

pub mod access;
mod device_set;
pub mod slots;
pub mod table;
mod views;

use crate::virtio::devices::block::{BlockDevice, BlockRole};
use crate::virtio::devices::mem::MemDevice;
use crate::virtio::devices::net::NetDevice;
use crate::virtio::devices::rng::RngDevice;
use crate::virtio::devices::vsock::VsockDevice;
use crate::virtio::guest_memory::{GuestAddress, GuestMemory};
use crate::virtio::transport::MmioTransport;
use crate::virtio::transport::registers::AccessWidth;
pub use access::{BusConfigError, BusEvent, BusViolation, IrqSink, NotifySource};
pub use table::{
    DeviceSet, EXTRA_VOLUME_SLOT_COUNT, FIRST_EXTRA_VOLUME_SLOT, FIRST_GSI, MMIO_WINDOW_BASE,
    SLOT_COUNT, Slot, kernel_command_line,
};

/// The device models in slot order, before they are bound to transports.
///
/// Optional slots are `None` when the Generation declared none of the capability they carry,
/// which is what keeps a read-only, network-free, or fixed-size machine from paying for a
/// device it would never use.
pub struct BusDevices {
    pub root: BlockDevice,
    pub overlay: Option<BlockDevice>,
    pub volume: Option<BlockDevice>,
    pub extra_volumes: [Option<BlockDevice>; EXTRA_VOLUME_SLOT_COUNT],
    pub net: Option<NetDevice>,
    pub vsock: VsockDevice,
    pub rng: RngDevice,
    pub mem: Option<MemDevice>,
}

impl BusDevices {
    /// The set these models make up.
    #[must_use]
    pub const fn device_set(&self) -> DeviceSet {
        let extra = contiguous_extra_count(&self.extra_volumes);
        DeviceSet::new(self.overlay.is_some(), self.net.is_some())
            .with_mem(self.mem.is_some())
            .with_volume(self.volume.is_some())
            .with_extra_volumes(if self.volume.is_some() { extra } else { 0 })
    }
}

/// The present transports at their fixed pages.
pub struct MmioBus {
    root: MmioTransport<BlockDevice>,
    overlay: Option<MmioTransport<BlockDevice>>,
    volume: Option<MmioTransport<BlockDevice>>,
    extra_volumes: [Option<MmioTransport<BlockDevice>>; EXTRA_VOLUME_SLOT_COUNT],
    net: Option<MmioTransport<NetDevice>>,
    vsock: MmioTransport<VsockDevice>,
    rng: MmioTransport<RngDevice>,
    mem: Option<MmioTransport<MemDevice>>,
}

/// Runs `$body` against the slot's transport, or yields `None` when the slot is absent.
///
/// Every caller has to decide what an absent slot means for it, so the macro refuses to guess:
/// a bus access rejects the address, a service pass reports nothing done, and a capture writes
/// the absent record. Yielding an `Option` is what forces each of those to be written down.
macro_rules! with_slot {
    ($bus:expr, $slot:expr, |$t:ident| $body:expr) => {
        match $slot {
            Slot::Root => {
                let $t = &mut $bus.root;
                Some($body)
            }
            Slot::Overlay => $bus.overlay.as_mut().map(|$t| $body),
            Slot::Net => $bus.net.as_mut().map(|$t| $body),
            Slot::Vsock => {
                let $t = &mut $bus.vsock;
                Some($body)
            }
            Slot::Rng => {
                let $t = &mut $bus.rng;
                Some($body)
            }
            Slot::Mem => $bus.mem.as_mut().map(|$t| $body),
            Slot::Volume => $bus.volume.as_mut().map(|$t| $body),
            Slot::ExtraVolume0 => $bus.extra_volumes[0].as_mut().map(|$t| $body),
            Slot::ExtraVolume1 => $bus.extra_volumes[1].as_mut().map(|$t| $body),
            Slot::ExtraVolume2 => $bus.extra_volumes[2].as_mut().map(|$t| $body),
            Slot::ExtraVolume3 => $bus.extra_volumes[3].as_mut().map(|$t| $body),
        }
    };
}
pub(super) use with_slot;

impl MmioBus {
    /// Binds the present device models to fresh transports.
    ///
    /// # Errors
    /// Rejects a block device in the wrong slot, non-contiguous extra volumes, or a transport
    /// misconfiguration.
    pub fn new(devices: BusDevices) -> Result<Self, BusConfigError> {
        check_role(Slot::Root, &devices.root, BlockRole::ImmutableRoot)?;
        if let Some(overlay) = &devices.overlay {
            check_role(Slot::Overlay, overlay, BlockRole::PrivateOverlay)?;
        }
        if let Some(volume) = &devices.volume {
            check_role(Slot::Volume, volume, BlockRole::DurableVolume)?;
        }
        let mut saw_none = false;
        for (index, extra) in devices.extra_volumes.iter().enumerate() {
            match extra {
                Some(device) => {
                    if devices.volume.is_none() || saw_none {
                        return Err(BusConfigError::ExtraVolumeLayout);
                    }
                    check_role(Slot::EXTRA_VOLUMES[index], device, BlockRole::ExtraVolume)?;
                }
                None => saw_none = true,
            }
        }
        let [e0, e1, e2, e3] = devices.extra_volumes;
        let extra_volumes = [
            e0.map(|d| transport(Slot::ExtraVolume0, d)).transpose()?,
            e1.map(|d| transport(Slot::ExtraVolume1, d)).transpose()?,
            e2.map(|d| transport(Slot::ExtraVolume2, d)).transpose()?,
            e3.map(|d| transport(Slot::ExtraVolume3, d)).transpose()?,
        ];
        Ok(Self {
            root: transport(Slot::Root, devices.root)?,
            overlay: devices
                .overlay
                .map(|device| transport(Slot::Overlay, device))
                .transpose()?,
            volume: devices
                .volume
                .map(|device| transport(Slot::Volume, device))
                .transpose()?,
            extra_volumes,
            net: devices
                .net
                .map(|device| transport(Slot::Net, device))
                .transpose()?,
            vsock: transport(Slot::Vsock, devices.vsock)?,
            rng: transport(Slot::Rng, devices.rng)?,
            mem: devices
                .mem
                .map(|device| transport(Slot::Mem, device))
                .transpose()?,
        })
    }

    /// Which optional slots this bus actually carries.
    #[must_use]
    pub const fn device_set(&self) -> DeviceSet {
        let extra = contiguous_extra_count(&self.extra_volumes);
        DeviceSet::new(self.overlay.is_some(), self.net.is_some())
            .with_mem(self.mem.is_some())
            .with_volume(self.volume.is_some())
            .with_extra_volumes(if self.volume.is_some() { extra } else { 0 })
    }

    /// Reads from a transport register or configuration byte range.
    ///
    /// # Errors
    /// Returns the typed rejection; the machine decides the observed value.
    pub fn dispatch_read(&mut self, gpa: u64, width: AccessWidth) -> Result<u64, BusViolation> {
        let (slot, offset) = Slot::from_gpa(gpa).ok_or(BusViolation::UnmappedAddress { gpa })?;
        // An absent slot's page is reserved but holds nothing, so it is unmapped rather than a
        // device that answers with zeros: a guest that was never told the page exists and reads
        // it anyway is doing something the machine should treat as fatal, not humour.
        with_slot!(self, slot, |t| t.read(offset, width))
            .ok_or(BusViolation::UnmappedAddress { gpa })?
            .map_err(|violation| BusViolation::Transport { slot, violation })
    }

    /// Applies a driver write.
    ///
    /// # Errors
    /// Returns the typed rejection; an accepted write never partially mutates state.
    pub fn dispatch_write<M: GuestMemory + ?Sized>(
        &mut self,
        gpa: u64,
        width: AccessWidth,
        value: u64,
        mem: &M,
    ) -> Result<BusEvent, BusViolation> {
        let (slot, offset) = Slot::from_gpa(gpa).ok_or(BusViolation::UnmappedAddress { gpa })?;
        let event = with_slot!(self, slot, |t| t.write(offset, width, value, mem))
            .ok_or(BusViolation::UnmappedAddress { gpa })?
            .map_err(|violation| BusViolation::Transport { slot, violation })?;
        Ok(BusEvent { slot, event })
    }

    /// Whether the slot has unacknowledged interrupt status.
    #[must_use]
    pub fn interrupt_pending(&self, slot: Slot) -> bool {
        self.interrupt_status(slot) != 0
    }

    /// Raw interrupt status of a slot; an absent slot can never have one pending.
    #[must_use]
    pub fn interrupt_status(&self, slot: Slot) -> u32 {
        match slot {
            Slot::Root => self.root.interrupt_status(),
            Slot::Overlay => self
                .overlay
                .as_ref()
                .map_or(0, MmioTransport::interrupt_status),
            Slot::Net => self.net.as_ref().map_or(0, MmioTransport::interrupt_status),
            Slot::Vsock => self.vsock.interrupt_status(),
            Slot::Rng => self.rng.interrupt_status(),
            Slot::Mem => self.mem.as_ref().map_or(0, MmioTransport::interrupt_status),
            Slot::Volume => self
                .volume
                .as_ref()
                .map_or(0, MmioTransport::interrupt_status),
            Slot::ExtraVolume0 | Slot::ExtraVolume1 | Slot::ExtraVolume2 | Slot::ExtraVolume3 => {
                slot.extra_volume_index()
                    .and_then(|i| self.extra_volumes[usize::from(i)].as_ref())
                    .map_or(0, MmioTransport::interrupt_status)
            }
        }
    }

    /// Signals the slot's GSI through the sink.
    ///
    /// # Errors
    /// Forwards the sink's failure.
    pub fn signal<S: IrqSink>(&self, slot: Slot, sink: &mut S) -> Result<(), S::Error> {
        sink.signal(slot.gsi())
    }

    /// Registers every `(slot, queue)` notification address with the source.
    ///
    /// # Errors
    /// Forwards the source's failure.
    pub fn register_notify_sources<N: NotifySource>(&self, source: &mut N) -> Result<(), N::Error> {
        for slot in self.device_set().present() {
            for queue in 0..slot.queue_count() {
                source.register(GuestAddress(slot.notify_addr()), slot, queue)?;
            }
        }
        Ok(())
    }
}

/// Counts contiguous present extra-volume slots starting at index 0.
const fn contiguous_extra_count<T>(slots: &[Option<T>; EXTRA_VOLUME_SLOT_COUNT]) -> u8 {
    let mut count = 0_usize;
    while count < EXTRA_VOLUME_SLOT_COUNT {
        if slots[count].is_none() {
            break;
        }
        count += 1;
    }
    #[allow(
        clippy::cast_possible_truncation,
        reason = "EXTRA_VOLUME_SLOT_COUNT is 4, which always fits in u8"
    )]
    {
        count as u8
    }
}

/// The bus moves to the device thread and is shared with the vCPU thread behind a mutex, so
/// every device model and backend must be `Send`; this fails to compile otherwise.
const _: () = {
    const fn assert_send<T: Send>() {}
    assert_send::<MmioBus>();
    assert_send::<BusDevices>();
};

fn check_role(slot: Slot, device: &BlockDevice, expected: BlockRole) -> Result<(), BusConfigError> {
    if device.role() == expected {
        Ok(())
    } else {
        Err(BusConfigError::BlockRole {
            slot,
            role: device.role(),
        })
    }
}

fn transport<D: crate::virtio::device::VirtioDevice>(
    slot: Slot,
    device: D,
) -> Result<MmioTransport<D>, BusConfigError> {
    MmioTransport::new(device).map_err(|error| BusConfigError::Transport { slot, error })
}

#[cfg(test)]
mod tests;
