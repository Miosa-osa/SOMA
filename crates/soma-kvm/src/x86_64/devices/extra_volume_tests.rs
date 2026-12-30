//! Extra data-volume construction tests on Linux `x86_64`.

use super::*;
use crate::virtio::{EXTRA_VOLUME_PLACEHOLDER_BYTES, Slot};

fn image(bytes: u64) -> File {
    let file = tempfile::tempfile().unwrap();
    file.set_len(bytes).unwrap();
    file
}

fn identity() -> DeviceIdentity {
    DeviceIdentity {
        guest_cid: 3,
        guest_mac: [0x02, 0x53, 0x4f, 0x4d, 0x41, 0x01],
    }
}

#[test]
fn build_bus_and_detached_builder_initialize_extra_volumes_as_four_kib_placeholders() {
    let devices = DeviceSet::FULL.with_extra_volumes(4);
    let disks = SandboxDisks {
        root: image(64 * 4096),
        overlay: Some(image(64 * 1024 * 1024)),
        volume: Some(image(10 * 1024 * 1024)),
        volume_placeholder: true,
    };
    let bus = build_bus(disks, identity(), devices, MachineContract::V3, None, false).unwrap();
    assert_eq!(bus.device_set(), devices);
    assert!(!bus.any_extra_volume_attached());
    for index in 0..4_u8 {
        let dev = bus.extra_volume(index).expect("extra slot").device();
        assert_eq!(dev.role(), BlockRole::ExtraVolume);
        assert!(dev.is_placeholder());
        assert!(dev.is_read_only());
        assert_eq!(dev.blk_size(), BLOCK_SIZE);
        assert_eq!(dev.capacity_sectors(), EXTRA_VOLUME_PLACEHOLDER_BYTES / 512);
    }

    let detached = build_devices_detached_overlay(
        image(64 * 4096),
        DetachedCapacities {
            overlay: Some(64 * 1024 * 1024),
            volume: Some(10 * 1024 * 1024),
        },
        identity(),
        devices,
        MachineContract::V3,
        None,
    )
    .unwrap();
    for slot in Slot::EXTRA_VOLUMES {
        let index = usize::from(slot.extra_volume_index().unwrap());
        let dev = detached.extra_volumes[index]
            .as_ref()
            .expect("detached extra");
        assert!(dev.is_placeholder());
        assert_eq!(dev.capacity_sectors(), EXTRA_VOLUME_PLACEHOLDER_BYTES / 512);
    }
}

#[test]
fn build_bus_refuses_extra_volumes_when_volume_file_is_missing() {
    let disks = SandboxDisks {
        root: image(64 * 4096),
        overlay: Some(image(64 * 1024 * 1024)),
        volume: None,
        volume_placeholder: false,
    };
    let Err(error) = build_bus(
        disks,
        identity(),
        DeviceSet::FULL.with_extra_volumes(4),
        MachineContract::V3,
        None,
        false,
    ) else {
        panic!("missing durable volume must be refused");
    };
    assert_eq!(error.phase(), Phase::Devices);
}
