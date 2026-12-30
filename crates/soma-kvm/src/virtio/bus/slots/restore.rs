//! The transport and device restore helpers of the bus, split out to hold their file inside
//! the source budget.
#[allow(
    clippy::wildcard_imports,
    reason = "this module is its parent's body moved wholesale; naming every import would obscure it"
)]
use super::*;

pub(super) fn restore_bus<M: GuestMemory + ?Sized>(
    devices: BusDevices,
    snapshots: &[SlotSnapshot],
    mem: &M,
) -> Result<MmioBus, SlotRestoreError> {
    let mut saw_none = false;
    for extra in &devices.extra_volumes {
        match extra {
            Some(_) if devices.volume.is_none() || saw_none => {
                return Err(SlotRestoreError::SlotSetMismatch {
                    expected: devices.device_set().present().count(),
                    actual: snapshots.len(),
                });
            }
            Some(_) => {}
            None => saw_none = true,
        }
    }
    let present = devices.device_set().present().collect::<Vec<_>>();
    if snapshots.len() != present.len() {
        return Err(SlotRestoreError::SlotSetMismatch {
            expected: present.len(),
            actual: snapshots.len(),
        });
    }
    for (expected, record) in present.iter().zip(snapshots) {
        if record.slot != *expected {
            return Err(SlotRestoreError::SlotMismatch {
                expected: *expected,
                actual: record.slot,
            });
        }
    }
    let record = |slot: Slot| snapshots.iter().find(|record| record.slot == slot);
    let BusDevices {
        mut root,
        mut overlay,
        mut volume,
        mut extra_volumes,
        mut net,
        mut vsock,
        mut rng,
        mem: mut mem_device,
    } = devices;
    let (Some(root_record), Some(vsock_record), Some(rng_record)) =
        (record(Slot::Root), record(Slot::Vsock), record(Slot::Rng))
    else {
        return Err(SlotRestoreError::SlotSetMismatch {
            expected: present.len(),
            actual: snapshots.len(),
        });
    };
    let overlay_record = record(Slot::Overlay);
    let volume_record = record(Slot::Volume);
    let net_record = record(Slot::Net);
    let mem_record = record(Slot::Mem);
    apply_device(Slot::Root, &mut root, root_record)?;
    if let (Some(device), Some(record)) = (overlay.as_mut(), overlay_record) {
        apply_device(Slot::Overlay, device, record)?;
    }
    if let (Some(device), Some(record)) = (volume.as_mut(), volume_record) {
        apply_device(Slot::Volume, device, record)?;
    }
    for (slot, device) in Slot::EXTRA_VOLUMES.into_iter().zip(&mut extra_volumes) {
        if let (Some(device), Some(record)) = (device.as_mut(), record(slot)) {
            apply_device(slot, device, record)?;
        }
    }
    if let (Some(device), Some(record)) = (net.as_mut(), net_record) {
        apply_device(Slot::Net, device, record)?;
    }
    apply_device(Slot::Vsock, &mut vsock, vsock_record)?;
    apply_device(Slot::Rng, &mut rng, rng_record)?;
    if let (Some(device), Some(record)) = (mem_device.as_mut(), mem_record) {
        apply_device(Slot::Mem, device, record)?;
    }
    let [e0, e1, e2, e3] = extra_volumes;
    let extra_volumes = [
        restore_optional(Slot::ExtraVolume0, e0, record(Slot::ExtraVolume0), mem)?,
        restore_optional(Slot::ExtraVolume1, e1, record(Slot::ExtraVolume1), mem)?,
        restore_optional(Slot::ExtraVolume2, e2, record(Slot::ExtraVolume2), mem)?,
        restore_optional(Slot::ExtraVolume3, e3, record(Slot::ExtraVolume3), mem)?,
    ];
    Ok(MmioBus {
        root: restore_transport(Slot::Root, root, root_record, mem)?,
        overlay: restore_optional(Slot::Overlay, overlay, overlay_record, mem)?,
        volume: restore_optional(Slot::Volume, volume, volume_record, mem)?,
        extra_volumes,
        net: restore_optional(Slot::Net, net, net_record, mem)?,
        vsock: restore_transport(Slot::Vsock, vsock, vsock_record, mem)?,
        rng: restore_transport(Slot::Rng, rng, rng_record, mem)?,
        mem: restore_optional(Slot::Mem, mem_device, mem_record, mem)?,
    })
}

fn restore_optional<D: VirtioDevice, M: GuestMemory + ?Sized>(
    slot: Slot,
    device: Option<D>,
    snapshot: Option<&SlotSnapshot>,
    mem: &M,
) -> Result<Option<MmioTransport<D>>, SlotRestoreError> {
    match (device, snapshot) {
        (Some(device), Some(snapshot)) => restore_transport(slot, device, snapshot, mem).map(Some),
        _ => Ok(None),
    }
}

fn apply_device<D: VirtioDevice>(
    slot: Slot,
    device: &mut D,
    snapshot: &SlotSnapshot,
) -> Result<(), SlotRestoreError> {
    device
        .restore_state(&snapshot.device)
        .map_err(|error| SlotRestoreError::Device { slot, error })
}

fn restore_transport<D: VirtioDevice, M: GuestMemory + ?Sized>(
    slot: Slot,
    device: D,
    snapshot: &SlotSnapshot,
    mem: &M,
) -> Result<MmioTransport<D>, SlotRestoreError> {
    MmioTransport::restore(device, &snapshot.transport, mem)
        .map_err(|error| SlotRestoreError::Transport { slot, error })
}
