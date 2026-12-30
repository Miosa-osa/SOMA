//! What a capture refuses about a machine's devices, and what a suspension settles before it.

use super::{
    SnapshotError,
    capture::admission::{admit, require_placeholder_volume, retire_ingress},
    quiesce::{drain_blocks, prove_guest_queues_idle, prove_no_ingress},
};
use crate::virtio::devices::block::backend::MemoryBackend;
use crate::virtio::devices::harness::{GuestRig, Seg};
use crate::virtio::devices::mem::{BLOCK_SIZE, MemDevice};
use crate::virtio::devices::net::backend::LoopbackBackend;
use crate::virtio::devices::rng::backend::CounterEntropy;
use crate::virtio::{
    BlockDevice, BlockRole, BusDevices, MmioBus, NetDevice, RecordingBacking, RngDevice,
    TransferShape, VsockDevice,
};

fn block(role: BlockRole, sectors: usize) -> BlockDevice {
    BlockDevice::new(
        role,
        Box::new(MemoryBackend::zeroed(
            sectors,
            role == BlockRole::ImmutableRoot,
        )),
        512,
        [0; 20],
        TransferShape::Undeclared,
    )
    .expect("block")
}

fn bus() -> MmioBus {
    let region = 4 * BLOCK_SIZE;
    MmioBus::new(BusDevices {
        root: block(BlockRole::ImmutableRoot, 8),
        overlay: None,
        volume: Some(block(BlockRole::DurableVolume, 8)),
        extra_volumes: [None, None, None, None],
        net: Some(NetDevice::new(
            Box::new(LoopbackBackend::default()),
            [0x02, 0x53, 0x4f, 0x4d, 0x41, 0x01],
        )),
        vsock: VsockDevice::new(3).expect("vsock"),
        rng: RngDevice::new(Box::new(CounterEntropy::default())),
        mem: Some(
            MemDevice::new(1 << 32, region, Box::new(RecordingBacking::default())).expect("mem"),
        ),
    })
    .expect("bus")
}

#[test]
fn a_generation_capture_accepts_only_a_placeholder_volume() {
    let mut bus = bus();
    // A freshly built machine carries the placeholder the Generation declared, which is the
    // device state a capture is allowed to read.
    assert!(require_placeholder_volume(&bus).is_ok());

    // The launch binds the Instance's own file over the placeholder before the guest runs, so a
    // machine that reached a capture in that state has tenant data behind a device whose
    // manifest would describe an empty disk. The refusal comes before every other check, so it
    // holds whatever the driver negotiated.
    bus.volume_mut()
        .expect("volume slot")
        .device_mut()
        .attach(Box::new(MemoryBackend::zeroed(8, false)))
        .expect("the launch's one swap");
    assert!(matches!(
        require_placeholder_volume(&bus),
        Err(SnapshotError::VolumeNotPlaceholder)
    ));
}

#[test]
fn a_suspension_is_refused_beforehand_for_what_its_capture_would_refuse() {
    let mut bus = bus();
    assert!(admit(&bus).is_ok());

    // Memory that was offered and not yet plugged can be plugged any time before the pause.
    let offer = |bus: &mut MmioBus, bytes| {
        let mem = bus.mem_mut().expect("memory slot").device_mut();
        mem.set_requested_size(bytes).expect("a size");
    };
    offer(&mut bus, BLOCK_SIZE);
    assert!(matches!(
        admit(&bus),
        Err(SnapshotError::MemoryPlugged { plugged_bytes: 0 })
    ));
    offer(&mut bus, 0);
    assert!(admit(&bus).is_ok());

    // Every launch of a Generation that declares a volume serves one, a scratch one at least.
    bus.volume_mut()
        .expect("volume slot")
        .device_mut()
        .attach(Box::new(MemoryBackend::zeroed(8, false)))
        .expect("the launch's one swap");
    assert!(matches!(
        admit(&bus),
        Err(SnapshotError::VolumeNotPlaceholder)
    ));
}

#[test]
fn a_networked_machine_whose_guest_acknowledged_a_suspend_can_be_read() {
    let mut bus = bus();
    // The host raised the link when the Instance's network was activated, and only the host can
    // lower it: the guest taking its interface down does not reach this gate.
    bus.net_mut().expect("net slot").device_mut().set_link(true);
    assert!(admit(&bus).is_ok());
    assert!(prove_no_ingress(&bus).is_err());

    retire_ingress(&mut bus);

    assert!(prove_no_ingress(&bus).is_ok());
}

/// The device thread stops before the vCPUs do, so a guest that writes has posted more by then.
#[test]
fn what_a_writing_guest_left_for_its_disk_is_written_and_not_a_reason_to_refuse() {
    let mut bus = bus();
    let mut rig = GuestRig::new(&[16]);
    rig.init(bus.volume_mut().expect("volume"), 1 << 32);
    let mut statuses = Vec::new();
    for sector in 0..3_u64 {
        let mut header = [0_u8; 16];
        header[0] = 1;
        header[8..].copy_from_slice(&sector.to_le_bytes());
        let header = rig.alloc(&header);
        let data = rig.alloc(&[0x5a; 512]);
        let status = rig.alloc(&[0xff]);
        rig.submit(
            0,
            &[
                Seg::readable(header, 16),
                Seg::readable(data, 512),
                Seg::writable(status, 1),
            ],
        );
        statuses.push(status);
    }
    assert!(prove_guest_queues_idle(&mut bus, &rig.mem).is_err());

    drain_blocks(&mut bus, &rig.mem).expect("written");

    assert!(prove_guest_queues_idle(&mut bus, &rig.mem).is_ok());
    for status in statuses {
        assert_eq!(rig.read(status, 1), [0]);
    }
    // The guest has not been told. The device thread that starts next does that.
    assert!(bus.interrupt_pending(crate::virtio::Slot::Volume));
}

fn bus_with_extra_volumes() -> MmioBus {
    let region = 4 * BLOCK_SIZE;
    let extra = [0_u8, 1, 2, 3].map(|index| {
        let mut serial = [0u8; 20];
        let label = format!("soma-vol-{index}");
        serial[..label.len()].copy_from_slice(label.as_bytes());
        Some(
            BlockDevice::extra_volume_placeholder(serial, TransferShape::Declared)
                .expect("placeholder"),
        )
    });
    MmioBus::new(BusDevices {
        root: block(BlockRole::ImmutableRoot, 8),
        overlay: None,
        volume: Some(block(BlockRole::DurableVolume, 8)),
        extra_volumes: extra,
        net: Some(NetDevice::new(
            Box::new(LoopbackBackend::default()),
            [0x02, 0x53, 0x4f, 0x4d, 0x41, 0x01],
        )),
        vsock: VsockDevice::new(3).expect("vsock"),
        rng: RngDevice::new(Box::new(CounterEntropy::default())),
        mem: Some(
            MemDevice::new(1 << 32, region, Box::new(RecordingBacking::default())).expect("mem"),
        ),
    })
    .expect("11-slot bus")
}

#[test]
fn attached_extra_volume_blocks_capture_and_suspension_until_released() {
    let mut bus = bus_with_extra_volumes();
    assert!(require_placeholder_volume(&bus).is_ok());
    assert!(admit(&bus).is_ok());

    for slot_index in 0..4_u8 {
        bus.extra_volume_mut(slot_index)
            .expect("extra slot")
            .device_mut()
            .attach_extra_volume(Box::new(MemoryBackend::zeroed(16, slot_index % 2 == 1)))
            .expect("attach extra");
        assert!(matches!(
            require_placeholder_volume(&bus),
            Err(SnapshotError::VolumeNotPlaceholder)
        ));
        assert!(matches!(
            admit(&bus),
            Err(SnapshotError::VolumeNotPlaceholder)
        ));

        bus.extra_volume_mut(slot_index)
            .expect("extra slot")
            .device_mut()
            .release_extra_volume()
            .expect("release extra");
        assert!(require_placeholder_volume(&bus).is_ok());
        assert!(admit(&bus).is_ok());
    }
}
