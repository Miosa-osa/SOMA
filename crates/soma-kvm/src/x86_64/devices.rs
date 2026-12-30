//! Construction of the declared device models behind the shared bus, and the bus handle itself.
//!
//! The immutable root is a preopened file handed in by the caller, the private overlay is
//! another when the Generation declared writable storage, the network device sits behind the
//! link-down loopback placeholder because this host has no TAP broker yet, the vsock device
//! carries the assigned guest CID, and entropy comes from a fresh `/dev/urandom` handle.
//! Nothing here registers with KVM.
//!
//! The set of devices is the Generation's, not a constant: a machine that declared no writable
//! storage gets no overlay device and a machine that declared no egress gets no network device.
//! The caller states the set it means and hands over resources for exactly it, and a
//! disagreement between the two is refused here rather than resolved by preferring one.

use std::{
    fs::File,
    sync::{Condvar, Mutex, MutexGuard, PoisonError},
};

use super::error::{MachineError, MachineErrorKind, Phase};
use crate::contract::MachineContract;
use crate::virtio::{
    BlockDevice, BlockRole, BusDevices, Detached, DeviceSet, EXTRA_VOLUME_SLOT_COUNT,
    LoopbackBackend, MemDevice, MmioBus, NetDevice, OsEntropy, RegionBacking, RngDevice,
    VsockDevice,
};

mod shape;

/// The hotplug region a machine placed, as `(guest address, bytes, host backing)`, or `None` for
/// a machine with no memory device.
pub(crate) type Hotplug = Option<(u64, u64, Box<dyn RegionBacking + Send>)>;

pub use shape::{BLOCK_SIZE, DeviceIdentity, SandboxDisks};
pub(crate) use shape::{DetachedCapacities, block_transfer, net_offloads};
use shape::{
    EXTRA_VOLUME_SERIALS, OVERLAY_SERIAL, ROOT_SERIAL, VOLUME_SERIAL, block, overlay_disagreement,
    serial, volume_disagreement,
};

/// The bus shared between the vCPU thread, the device thread, and the control channel.
///
/// The condition variable is signalled after every device-thread pass and by the vCPU thread
/// when it stops, so a control-channel waiter never sleeps past a state change.
/// The optional block devices, grouped so a builder takes one argument for both.
struct OptionalBlocks {
    overlay: Option<BlockDevice>,
    volume: Option<BlockDevice>,
}

pub(crate) struct SharedBus {
    bus: Mutex<MmioBus>,
    changed: Condvar,
}

impl SharedBus {
    pub(crate) fn new(bus: MmioBus) -> Self {
        Self {
            bus: Mutex::new(bus),
            changed: Condvar::new(),
        }
    }

    /// Locks the bus; a poisoned lock is recovered because every state it guards is bounded
    /// and the guest is about to be torn down anyway.
    pub(crate) fn lock(&self) -> MutexGuard<'_, MmioBus> {
        self.bus.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) const fn changed(&self) -> &Condvar {
        &self.changed
    }

    pub(crate) fn notify_all(&self) {
        self.changed.notify_all();
    }
}

/// Binds the declared device models to fresh transports.
pub(crate) fn build_bus(
    disks: SandboxDisks,
    identity: DeviceIdentity,
    devices: DeviceSet,
    contract: MachineContract,
    hotplug: Hotplug,
    ephemeral_writeback: bool,
) -> Result<MmioBus, MachineError> {
    MmioBus::new(build_devices(
        disks,
        identity,
        devices,
        contract,
        hotplug,
        ephemeral_writeback,
    )?)
    .map_err(|error| MachineError::new(Phase::Devices, MachineErrorKind::Bus(error)))
}

/// Constructs the declared device models with fresh backends and no transport binding.
///
/// Snapshot restore needs the unbound models so it can rebuild every transport from captured
/// state instead of from the power-on defaults `build_bus` installs.
pub(crate) fn build_devices(
    disks: SandboxDisks,
    identity: DeviceIdentity,
    devices: DeviceSet,
    contract: MachineContract,
    hotplug: Hotplug,
    ephemeral_writeback: bool,
) -> Result<BusDevices, MachineError> {
    let overlay = match (devices.overlay(), disks.overlay) {
        (true, Some(file)) => Some(block(
            BlockRole::PrivateOverlay,
            file,
            false,
            ephemeral_writeback,
            OVERLAY_SERIAL,
            block_transfer(contract),
        )?),
        (false, None) => None,
        _ => return Err(overlay_disagreement()),
    };
    let volume = match (devices.volume(), disks.volume) {
        (true, Some(file)) => {
            let device = block(
                BlockRole::DurableVolume,
                file,
                false,
                false,
                VOLUME_SERIAL,
                block_transfer(contract),
            )?;
            // A capture attaches the scratch file its device is declared with and marks it as the
            // placeholder, so the device stands on it: the guest sees a disk with nothing on it,
            // the snapshot guard accepts the machine because no tenant data is behind the device,
            // and the next attach binds the Instance's own file over it.
            //
            // A launch is given the file the machine will write, so its device serves that file
            // from the first instruction: there is no swap to wait for, and a second store must
            // not replace what the guest is already writing.
            Some(if disks.volume_placeholder {
                device
            } else {
                device.into_serving()
            })
        }
        (false, None) => None,
        _ => return Err(volume_disagreement()),
    };
    build_around_overlay(
        disks.root,
        OptionalBlocks { overlay, volume },
        identity,
        devices,
        contract,
        hotplug,
    )
}

/// Builds the declared device models with the private overlay declared rather than held.
///
/// A prepared worker is built before the Instance it will serve exists, and the prepared worker
/// protocol forbids it from holding a private disk head until it is claimed. The overlay device
/// still has to exist by then, because having built it is most of what preparing a worker in
/// advance buys, so it is built against the capacity the head will have and the head itself is
/// attached at claim. A machine with no overlay at all declares no capacity and gets no device.
///
/// # Errors
///
/// Returns the typed device failure, exactly as [`build_devices`] does.
pub(crate) fn build_devices_detached_overlay(
    root: File,
    capacities: DetachedCapacities,
    identity: DeviceIdentity,
    devices: DeviceSet,
    contract: MachineContract,
    hotplug: Hotplug,
) -> Result<BusDevices, MachineError> {
    let DetachedCapacities {
        overlay: overlay_capacity_bytes,
        volume: volume_capacity_bytes,
    } = capacities;
    let overlay = match (devices.overlay(), overlay_capacity_bytes) {
        (true, Some(capacity)) => Some(
            BlockDevice::new(
                BlockRole::PrivateOverlay,
                Box::new(Detached::new(capacity, false)),
                BLOCK_SIZE,
                serial(OVERLAY_SERIAL),
                block_transfer(contract),
            )
            .map_err(|error| MachineError::new(Phase::Devices, MachineErrorKind::Block(error)))?,
        ),
        (false, None) => None,
        _ => return Err(overlay_disagreement()),
    };
    // The volume device is built exactly as the overlay is: declared against the capacity it
    // will have, with the backing attached later. ADR 0053 requires the volume to be present
    // in the captured device state backed by a placeholder, so the restore reproduces this
    // device and the launch binds the Instance's own file over it.
    let volume = match (devices.volume(), volume_capacity_bytes) {
        (true, Some(capacity)) => Some(
            BlockDevice::new(
                BlockRole::DurableVolume,
                Box::new(Detached::new(capacity, false)),
                BLOCK_SIZE,
                serial(VOLUME_SERIAL),
                block_transfer(contract),
            )
            .map_err(|error| MachineError::new(Phase::Devices, MachineErrorKind::Block(error)))?,
        ),
        (false, None) => None,
        _ => return Err(volume_disagreement()),
    };
    build_around_overlay(
        root,
        OptionalBlocks { overlay, volume },
        identity,
        devices,
        contract,
        hotplug,
    )
}

/// The devices that are the same however the overlay was obtained.
///
/// The memory device is built from the hotplug region the machine placed, its guest address and
/// size, and the backing over the host memory behind it, because the region's placement belongs
/// to the machine and not to the device table.
fn build_around_overlay(
    root: File,
    blocks: OptionalBlocks,
    identity: DeviceIdentity,
    devices: DeviceSet,
    contract: MachineContract,
    hotplug: Hotplug,
) -> Result<BusDevices, MachineError> {
    if devices.mem() != hotplug.is_some() {
        return Err(MachineError::invalid(
            Phase::Devices,
            "the device set and the hotplug region disagree",
        ));
    }
    let mem = hotplug
        .map(|(addr, size, backing)| {
            MemDevice::new(addr, size, backing).map_err(|_| {
                MachineError::invalid(
                    Phase::Devices,
                    "the hotplug region is not a valid memory device",
                )
            })
        })
        .transpose()?;
    let OptionalBlocks { overlay, volume } = blocks;
    let extra_count = usize::from(devices.extra_volumes());
    if extra_count > 0 && volume.is_none() {
        return Err(volume_disagreement());
    }
    let mut extra_volumes = [const { None }; EXTRA_VOLUME_SLOT_COUNT];
    let transfer = block_transfer(contract);
    for (index, slot) in extra_volumes.iter_mut().enumerate().take(extra_count) {
        *slot = Some(
            BlockDevice::extra_volume_placeholder(serial(EXTRA_VOLUME_SERIALS[index]), transfer)
                .map_err(|error| {
                    MachineError::new(Phase::Devices, MachineErrorKind::Block(error))
                })?,
        );
    }
    let root = block(
        BlockRole::ImmutableRoot,
        root,
        true,
        false,
        ROOT_SERIAL,
        transfer,
    )?;
    let net = devices.net().then(|| {
        NetDevice::with_offloads(
            Box::new(LoopbackBackend::default()),
            identity.guest_mac,
            net_offloads(contract),
        )
    });
    let vsock = VsockDevice::new(u64::from(identity.guest_cid))
        .map_err(|error| MachineError::new(Phase::Devices, MachineErrorKind::Vsock(error)))?;
    let entropy = OsEntropy::open()
        .map_err(|error| MachineError::new(Phase::Devices, MachineErrorKind::Entropy(error)))?;
    let rng = RngDevice::new(Box::new(entropy));
    Ok(BusDevices {
        root,
        overlay,
        volume,
        extra_volumes,
        net,
        vsock,
        rng,
        mem,
    })
}

#[cfg(test)]
mod extra_volume_tests;
#[cfg(test)]
mod tests;
