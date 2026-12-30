//! The device builders' own tests: geometry, identity, role checks and the volume slot.

use super::*;
use crate::virtio::{
    NET_FEATURES, NET_OFFLOAD_FEATURES, NET_OFFLOAD_QUEUE_MAX, NET_QUEUE_MAX, Slot,
    VIRTIO_BLK_F_RO, VirtioDevice as _,
};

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

fn full_disks() -> SandboxDisks {
    SandboxDisks {
        root: image(64 * 4096),
        overlay: Some(image(64 * 1024 * 1024)),
        volume: None,
        volume_placeholder: false,
    }
}

#[test]
fn builds_the_five_slots_with_fixed_geometry_and_identity() {
    let bus = build_bus(
        full_disks(),
        identity(),
        DeviceSet::FULL,
        MachineContract::V1,
        None,
        false,
    )
    .unwrap();
    assert_eq!(bus.root().device().role(), BlockRole::ImmutableRoot);
    assert_eq!(bus.root().device().blk_size(), BLOCK_SIZE);
    assert_eq!(bus.root().device().capacity_sectors(), 64 * 8);
    assert_ne!(bus.root().device().feature_allowlist_ro(), 0);
    assert_eq!(
        bus.overlay().unwrap().device().role(),
        BlockRole::PrivateOverlay
    );
    assert_eq!(bus.vsock().device().guest_cid(), 3);
    assert_eq!(bus.net().unwrap().device().mac(), identity().guest_mac);
    assert!(!bus.net().unwrap().device().link_up());
    assert_eq!(Slot::ALL.len(), 11);
    assert!(bus.mem().is_none());
}

#[test]
fn a_capture_attaches_a_placeholder_the_device_stands_on() {
    // A capture hands over a scratch file of the class the Generation declares and marks it as the
    // placeholder. The device has to stand on it: the snapshot guard refuses a machine whose
    // volume already holds the Instance's own file, because a capture publishes device state and
    // never tenant data, and the guest must see a disk with nothing on it.
    let mut disks = full_disks();
    disks.volume = Some(image(10240 * 1024 * 1024));
    disks.volume_placeholder = true;
    let bus = build_bus(
        disks,
        identity(),
        DeviceSet::FULL.with_volume(true),
        MachineContract::V1,
        None,
        false,
    )
    .unwrap();
    assert!(
        bus.volume()
            .expect("the volume slot")
            .device()
            .is_placeholder()
    );
}

#[test]
fn a_launch_attaches_the_instances_volume_and_the_device_serves_it() {
    // A launch is handed the Instance's own file, so there is no placeholder to stand on and no
    // swap to wait for: the guest writes the file it was given.
    let mut disks = full_disks();
    disks.volume = Some(image(10240 * 1024 * 1024));
    let bus = build_bus(
        disks,
        identity(),
        DeviceSet::FULL.with_volume(true),
        MachineContract::V1,
        None,
        false,
    )
    .unwrap();
    assert!(
        !bus.volume()
            .expect("the volume slot")
            .device()
            .is_placeholder()
    );
}

#[test]
fn a_volume_device_over_a_zero_length_file_is_refused() {
    // Why the placeholder carries the class's length and a flag rather than being zero length: a
    // block device with no capacity cannot be built at all, so a zero-length file is not a device
    // a capture could attach.
    let mut disks = full_disks();
    disks.volume = Some(image(0));
    disks.volume_placeholder = true;
    let refused = build_bus(
        disks,
        identity(),
        DeviceSet::FULL.with_volume(true),
        MachineContract::V1,
        None,
        false,
    );
    assert!(refused.is_err());
}

fn region() -> (u64, u64, Box<dyn RegionBacking + Send>) {
    let backing: Box<dyn RegionBacking + Send> =
        Box::new(crate::virtio::RecordingBacking::default());
    (0x20_0000_0000, 64 * 2 * 1024 * 1024, backing)
}

#[test]
fn a_declared_memory_device_is_built_over_the_region_the_machine_placed() {
    let bus = build_bus(
        full_disks(),
        identity(),
        DeviceSet::FULL_WITH_MEM,
        MachineContract::V2,
        Some(region()),
        false,
    )
    .unwrap();
    assert_eq!(bus.device_set(), DeviceSet::FULL_WITH_MEM);
    let mem = bus.mem().expect("the memory slot").device();
    assert_eq!(mem.region_addr(), 0x20_0000_0000);
    assert_eq!(mem.region_size(), 64 * 2 * 1024 * 1024);
    assert_eq!(mem.plugged_size(), 0);
}

#[test]
fn a_device_set_and_a_region_that_disagree_are_refused_both_ways() {
    let declared_without_region = build_bus(
        full_disks(),
        identity(),
        DeviceSet::FULL_WITH_MEM,
        MachineContract::V2,
        None,
        false,
    );
    assert!(declared_without_region.is_err());
    let region_without_declaration = build_bus(
        full_disks(),
        identity(),
        DeviceSet::FULL,
        MachineContract::V2,
        Some(region()),
        false,
    );
    assert!(region_without_declaration.is_err());
}

#[test]
fn builds_only_the_declared_devices() {
    let disks = SandboxDisks {
        root: image(64 * 4096),
        overlay: None,
        volume: None,
        volume_placeholder: false,
    };
    let bus = build_bus(
        disks,
        identity(),
        DeviceSet::new(false, false),
        MachineContract::V1,
        None,
        false,
    )
    .unwrap();
    assert!(bus.overlay().is_none());
    assert!(bus.net().is_none());
    assert_eq!(bus.device_set(), DeviceSet::new(false, false));
    assert_eq!(bus.device_set().present().count(), 3);
}

#[test]
fn refuses_a_head_the_declared_set_has_no_slot_for() {
    let Err(error) = build_bus(
        full_disks(),
        identity(),
        DeviceSet::new(false, true),
        MachineContract::V1,
        None,
        false,
    ) else {
        panic!("an overlay handed to a machine with no overlay slot must be refused");
    };
    assert_eq!(error.phase(), Phase::Devices);
    let disks = SandboxDisks {
        root: image(64 * 4096),
        overlay: None,
        volume: None,
        volume_placeholder: false,
    };
    let Err(error) = build_bus(
        disks,
        identity(),
        DeviceSet::FULL,
        MachineContract::V2,
        None,
        false,
    ) else {
        panic!("a declared overlay with no head must be refused");
    };
    assert_eq!(error.phase(), Phase::Devices);
}

#[test]
fn rejects_a_reserved_cid_and_an_unaligned_root() {
    let Err(error) = build_bus(
        full_disks(),
        DeviceIdentity {
            guest_cid: 2,
            ..identity()
        },
        DeviceSet::FULL,
        MachineContract::V1,
        None,
        false,
    ) else {
        panic!("a reserved CID must be rejected");
    };
    assert_eq!(error.phase(), Phase::Devices);
    assert!(matches!(error.kind(), MachineErrorKind::Vsock(_)));
    let disks = SandboxDisks {
        root: image(4096 + 512),
        overlay: Some(image(64 * 1024 * 1024)),
        volume: None,
        volume_placeholder: false,
    };
    let Err(error) = build_bus(
        disks,
        identity(),
        DeviceSet::FULL,
        MachineContract::V2,
        None,
        false,
    ) else {
        panic!("an unaligned root must be rejected");
    };
    assert!(matches!(error.kind(), MachineErrorKind::Block(_)));
}

impl BlockDevice {
    fn feature_allowlist_ro(&self) -> u64 {
        self.features() & VIRTIO_BLK_F_RO
    }
}

#[test]
fn contract_v7_enables_net_offloads_and_v6_keeps_legacy_surface() {
    let legacy = build_bus(
        full_disks(),
        identity(),
        DeviceSet::FULL,
        MachineContract::V6,
        None,
        false,
    )
    .unwrap();
    let legacy_net = legacy.net().expect("net device").device();
    assert_eq!(legacy_net.feature_allowlist(), NET_FEATURES);
    assert_eq!(legacy_net.queue_max_sizes(), &NET_QUEUE_MAX);

    let fast = build_bus(
        full_disks(),
        identity(),
        DeviceSet::FULL,
        MachineContract::V7,
        None,
        true,
    )
    .unwrap();
    let fast_net = fast.net().expect("net device").device();
    assert_eq!(fast_net.feature_allowlist(), NET_OFFLOAD_FEATURES);
    assert_eq!(fast_net.queue_max_sizes(), &NET_OFFLOAD_QUEUE_MAX);
}
