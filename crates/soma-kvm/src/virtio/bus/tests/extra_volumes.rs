//! Extra dynamic data-volume slots (`7..=10`, `/dev/vdd..vdg`) on the MMIO bus.

use super::*;
use crate::virtio::devices::block::backend::MemoryBackend;
use crate::virtio::devices::block::{EXTRA_VOLUME_PLACEHOLDER_BYTES, TransferShape};
use crate::virtio::devices::harness::GuestRig;
use crate::virtio::transport::INTERRUPT_CONFIG_CHANGE;

fn extra_placeholder(index: u8) -> BlockDevice {
    let mut serial = [0u8; 20];
    let label = format!("soma-vol-{index}");
    serial[..label.len()].copy_from_slice(label.as_bytes());
    BlockDevice::extra_volume_placeholder(serial, TransferShape::Undeclared).expect("placeholder")
}

fn full_with_extra(count: u8) -> BusDevices {
    let mut dev = devices([2, 0, 0, 0, 0, 1]);
    dev.volume = Some(block(BlockRole::DurableVolume));
    for index in 0..usize::from(count) {
        dev.extra_volumes[index] = Some(extra_placeholder(u8::try_from(index).unwrap()));
    }
    dev
}

#[test]
fn extra_volume_slots_occupy_pages_seven_through_ten_and_gsis_twelve_through_fifteen() {
    assert_eq!(SLOT_COUNT, 11);
    assert_eq!(EXTRA_VOLUME_SLOT_COUNT, 4);
    assert_eq!(FIRST_EXTRA_VOLUME_SLOT, 7);
    for (index, slot) in Slot::EXTRA_VOLUMES.into_iter().enumerate() {
        let idx = u8::try_from(index).unwrap();
        assert_eq!(Slot::extra_volume(idx), Some(slot));
        assert_eq!(slot.extra_volume_index(), Some(idx));
        assert!(slot.is_extra_volume());
        assert!(slot.is_block());
        assert_eq!(slot.index(), 7 + idx);
        assert_eq!(slot.base(), 0xd000_7000 + 0x1000 * u64::from(idx));
        assert_eq!(slot.end(), 0xd000_7fff + 0x1000 * u64::from(idx));
        assert_eq!(slot.gsi(), 12 + u32::from(idx));
        assert_eq!(slot.device_id(), 2);
        assert_eq!(slot.queue_count(), 1);
    }
    assert_eq!(Slot::extra_volume(4), None);
    assert!(!Slot::Volume.is_extra_volume());
    assert!(Slot::Volume.is_block());
    assert!(!Slot::Net.is_block());
}

#[test]
fn device_set_with_extra_volumes_keeps_defaults_zero_and_enforces_bounds() {
    assert_eq!(DeviceSet::FULL.extra_volumes(), 0);
    assert_eq!(DeviceSet::FULL.extra_volume_count(), 0);
    assert_eq!(DeviceSet::FULL_WITH_MEM.extra_volumes(), 0);
    assert!(!DeviceSet::FULL.has(Slot::ExtraVolume0));

    // Zero extra volumes leaves the volume flag untouched.
    let untouched = DeviceSet::FULL.with_extra_volumes(0);
    assert_eq!(untouched, DeviceSet::FULL);
    assert!(!untouched.volume());

    for count in 1..=4_u8 {
        let set = DeviceSet::FULL.with_extra_volumes(count);
        assert_eq!(set.extra_volumes(), count);
        assert_eq!(set.extra_volume_count(), count);
        assert!(
            set.volume(),
            "extra volumes require slot 6 to keep vdd..vdg"
        );
        for idx in 0..4_u8 {
            let slot = Slot::extra_volume(idx).unwrap();
            assert_eq!(set.has(slot), idx < count);
        }
        assert_eq!(set.with_volume(false).extra_volumes(), 0);
    }

    assert_eq!(DeviceSet::FULL.try_with_extra_volumes(5), None);
    let line = kernel_command_line(DeviceSet::FULL.with_extra_volumes(4));
    assert!(line.contains("virtio_mmio.device=4K@0xd0006000:11:6"));
    assert!(line.contains("virtio_mmio.device=4K@0xd0007000:12:7"));
    assert!(line.contains("virtio_mmio.device=4K@0xd0008000:13:8"));
    assert!(line.contains("virtio_mmio.device=4K@0xd0009000:14:9"));
    assert!(line.contains("virtio_mmio.device=4K@0xd000a000:15:10"));
}

#[test]
fn bus_constructor_enforces_contiguous_extra_volume_layout_and_role() {
    let mut no_volume = devices([2, 0, 0, 0, 0, 1]);
    no_volume.extra_volumes[0] = Some(extra_placeholder(0));
    assert_eq!(
        MmioBus::new(no_volume).err(),
        Some(BusConfigError::ExtraVolumeLayout)
    );

    let mut sparse = devices([2, 0, 0, 0, 0, 1]);
    sparse.volume = Some(block(BlockRole::DurableVolume));
    sparse.extra_volumes[1] = Some(extra_placeholder(1));
    assert_eq!(
        MmioBus::new(sparse).err(),
        Some(BusConfigError::ExtraVolumeLayout)
    );

    let mut wrong_role = devices([2, 0, 0, 0, 0, 1]);
    wrong_role.volume = Some(block(BlockRole::DurableVolume));
    wrong_role.extra_volumes[0] = Some(block(BlockRole::DurableVolume));
    assert_eq!(
        MmioBus::new(wrong_role).err(),
        Some(BusConfigError::BlockRole {
            slot: Slot::ExtraVolume0,
            role: BlockRole::DurableVolume,
        })
    );
}

#[test]
fn extra_volume_bus_tracks_attachment_mask_config_interrupts_and_snapshot_restore() {
    let mut bus = MmioBus::new(full_with_extra(4)).expect("11-slot bus");
    assert_eq!(bus.device_set(), DeviceSet::FULL.with_extra_volumes(4));
    assert_eq!(bus.extra_volume_attached_mask(), 0);
    assert!(!bus.any_extra_volume_attached());
    assert!(bus.extra_volume(4).is_none());

    let rig = GuestRig::new(&[16]);
    init_slot(
        &mut bus,
        &rig,
        Slot::ExtraVolume0,
        BlockRole::ExtraVolume.features(TransferShape::Undeclared),
    );

    // Attach slot 0 rw and slot 2 ro, and raise config-change notifications.
    let slot0 = bus.extra_volume_mut(0).expect("slot 0");
    slot0
        .device_mut()
        .attach_extra_volume(Box::new(MemoryBackend::zeroed(32, false)))
        .expect("attach rw");
    slot0.signal_config_change();
    assert_eq!(
        bus.interrupt_status(Slot::ExtraVolume0) & INTERRUPT_CONFIG_CHANGE,
        INTERRUPT_CONFIG_CHANGE
    );

    let slot2 = bus.extra_volume_mut(2).expect("slot 2");
    slot2
        .device_mut()
        .attach_extra_volume(Box::new(MemoryBackend::zeroed(16, true)))
        .expect("attach ro");
    assert_eq!(bus.extra_volume_attached_mask(), 0b0101);
    assert!(bus.any_extra_volume_attached());

    // Release back to placeholder and verify mask clears and snapshot round-trips.
    bus.extra_volume_mut(0)
        .unwrap()
        .device_mut()
        .release_extra_volume()
        .unwrap();
    bus.extra_volume_mut(2)
        .unwrap()
        .device_mut()
        .release_extra_volume()
        .unwrap();
    assert_eq!(bus.extra_volume_attached_mask(), 0);
    assert!(!bus.any_extra_volume_attached());
    assert_eq!(
        bus.extra_volume(0).unwrap().device().capacity_sectors(),
        EXTRA_VOLUME_PLACEHOLDER_BYTES / 512
    );

    let snapshots = bus.snapshot_all();
    assert_eq!(snapshots.len(), 10);
    assert_eq!(snapshots[6].slot, Slot::ExtraVolume0);
    assert_eq!(snapshots[9].slot, Slot::ExtraVolume3);
    let restored = MmioBus::restore(full_with_extra(4), &snapshots, &rig.mem).expect("restore");
    assert_eq!(restored.device_set(), DeviceSet::FULL.with_extra_volumes(4));
    assert!(restored.extra_volume(0).unwrap().is_active());
    assert!(!restored.any_extra_volume_attached());
}
