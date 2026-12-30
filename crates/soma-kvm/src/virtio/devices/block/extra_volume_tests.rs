//! Dynamic capacity, read-only enforcement, placeholder semantics, and state codec for
//! `BlockRole::ExtraVolume`.

use super::backend::{FileBackend, MemoryBackend};
use super::request::{
    VIRTIO_BLK_S_IOERR, VIRTIO_BLK_S_OK, VIRTIO_BLK_T_FLUSH, VIRTIO_BLK_T_IN, VIRTIO_BLK_T_OUT,
};
use super::state::BlockState;
use super::*;
use crate::virtio::device::DeviceStateError;
use crate::virtio::devices::harness::{GuestRig, Seg};
use crate::virtio::transport::MmioTransport;

const SERIAL: [u8; BLOCK_SERIAL_LEN] = *b"soma-vol-0\0\0\0\0\0\0\0\0\0\0";

fn submit_op(
    transport: &mut MmioTransport<BlockDevice>,
    rig: &mut GuestRig,
    op_type: u32,
    sector: u64,
    data: &[u8],
) -> (u8, Vec<u8>) {
    let mut header = [0u8; 16];
    header[0..4].copy_from_slice(&op_type.to_le_bytes());
    header[8..16].copy_from_slice(&sector.to_le_bytes());
    let header_addr = rig.alloc(&header);
    let status_addr = rig.alloc(&[0xff]);
    let data_len = u32::try_from(data.len()).unwrap();
    let data_addr = match op_type {
        VIRTIO_BLK_T_IN => {
            let addr = rig.alloc(&vec![0xaa; data.len()]);
            rig.submit(
                0,
                &[
                    Seg::readable(header_addr, 16),
                    Seg::writable(addr, data_len),
                    Seg::writable(status_addr, 1),
                ],
            );
            Some(addr)
        }
        VIRTIO_BLK_T_OUT => {
            let addr = rig.alloc(data);
            rig.submit(
                0,
                &[
                    Seg::readable(header_addr, 16),
                    Seg::readable(addr, data_len),
                    Seg::writable(status_addr, 1),
                ],
            );
            None
        }
        VIRTIO_BLK_T_FLUSH => {
            rig.submit(
                0,
                &[
                    Seg::readable(header_addr, 16),
                    Seg::writable(status_addr, 1),
                ],
            );
            None
        }
        _ => panic!("unsupported test op {op_type}"),
    };
    let report =
        crate::virtio::devices::service::service_queue(transport, &rig.mem, 0, 8).expect("service");
    assert_eq!(report.completed, 1);
    let status = rig.read(status_addr, 1)[0];
    let bytes = data_addr.map_or_else(Vec::new, |addr| rig.read(addr, data.len()));
    (status, bytes)
}

#[test]
fn placeholder_is_four_kib_read_only_zeroes_without_ro_feature_bit() {
    let dev =
        BlockDevice::extra_volume_placeholder(SERIAL, TransferShape::Declared).expect("built");
    assert_eq!(dev.role(), BlockRole::ExtraVolume);
    assert!(dev.is_placeholder());
    assert!(dev.is_read_only());
    assert_eq!(dev.blk_size(), 4096);
    assert_eq!(
        dev.capacity_sectors(),
        EXTRA_VOLUME_PLACEHOLDER_BYTES / SECTOR_SIZE
    );
    assert_eq!(dev.features() & VIRTIO_BLK_F_RO, 0);
    assert_ne!(dev.features() & VIRTIO_BLK_F_FLUSH, 0);

    let mut cfg = [0u8; 8];
    dev.read_config(0, &mut cfg).expect("config read");
    assert_eq!(u64::from_le_bytes(cfg), 8);

    let features = dev.features();
    let mut transport = MmioTransport::new(dev).expect("transport");
    let mut rig = GuestRig::new(&[16]);
    rig.init(&mut transport, features);

    let (status, read) = submit_op(&mut transport, &mut rig, VIRTIO_BLK_T_IN, 0, &[0; 512]);
    assert_eq!(status, VIRTIO_BLK_S_OK);
    assert_eq!(read, vec![0u8; 512]);

    let (status, _) = submit_op(&mut transport, &mut rig, VIRTIO_BLK_T_OUT, 0, &[0x5a; 512]);
    assert_eq!(status, VIRTIO_BLK_S_IOERR);
}

#[test]
fn attach_and_release_handle_rw_ro_dynamic_capacity_and_validation() {
    let dev =
        BlockDevice::extra_volume_placeholder(SERIAL, TransferShape::Undeclared).expect("built");
    let features = dev.features();
    let mut transport = MmioTransport::new(dev).expect("transport");
    let mut rig = GuestRig::new(&[32]);
    rig.init(&mut transport, features);

    // Rejects standard attach() and invalid capacities.
    assert_eq!(
        transport
            .device_mut()
            .attach(Box::new(MemoryBackend::zeroed(8, false))),
        Err(BlockConfigError::RoleMismatch)
    );
    assert_eq!(
        transport
            .device_mut()
            .attach_extra_volume(Box::new(MemoryBackend::zeroed(1, false))),
        Err(BlockConfigError::InvalidCapacity {
            capacity_bytes: 512
        })
    );
    assert_eq!(
        transport
            .device_mut()
            .attach_extra_volume(Box::new(MemoryBackend::zeroed(0, false))),
        Err(BlockConfigError::InvalidCapacity { capacity_bytes: 0 })
    );

    // Attach rw 16 KiB (32 sectors): capacity grows, writes succeed, second attach refused.
    let epoch0 = transport.device().reset_epoch();
    transport
        .device_mut()
        .attach_extra_volume(Box::new(MemoryBackend::zeroed(32, false)))
        .expect("attach rw");
    assert!(!transport.device().is_placeholder());
    assert!(!transport.device().is_read_only());
    assert_eq!(transport.device().capacity_sectors(), 32);
    assert_eq!(transport.device().reset_epoch(), epoch0 + 1);
    assert_eq!(
        transport
            .device_mut()
            .attach_extra_volume(Box::new(MemoryBackend::zeroed(32, false))),
        Err(BlockConfigError::AlreadyAttached)
    );

    let pattern = vec![0x42u8; 512];
    let (status, _) = submit_op(&mut transport, &mut rig, VIRTIO_BLK_T_OUT, 24, &pattern);
    assert_eq!(status, VIRTIO_BLK_S_OK);
    let (status, read) = submit_op(&mut transport, &mut rig, VIRTIO_BLK_T_IN, 24, &[0; 512]);
    assert_eq!(status, VIRTIO_BLK_S_OK);
    assert_eq!(read, pattern);

    // Release back to 4 KiB read-only zero placeholder (idempotent on second call).
    transport.device_mut().release_extra_volume().expect("rel");
    assert!(transport.device().is_placeholder());
    assert!(transport.device().is_read_only());
    assert_eq!(transport.device().capacity_sectors(), 8);
    let epoch_rel = transport.device().reset_epoch();
    assert_eq!(epoch_rel, epoch0 + 2);
    transport.device_mut().release_extra_volume().expect("idem");
    assert_eq!(transport.device().reset_epoch(), epoch_rel);

    // Attach read-only 16 KiB: reads succeed, writes fail closed, release skips sync_durable.
    transport
        .device_mut()
        .attach_extra_volume(Box::new(MemoryBackend::zeroed(32, true)))
        .expect("attach ro");
    assert!(!transport.device().is_placeholder());
    assert!(transport.device().is_read_only());
    let (status, read) = submit_op(&mut transport, &mut rig, VIRTIO_BLK_T_IN, 24, &[0; 512]);
    assert_eq!(status, VIRTIO_BLK_S_OK);
    assert_eq!(read, vec![0u8; 512]);
    let (status, _) = submit_op(&mut transport, &mut rig, VIRTIO_BLK_T_OUT, 0, &[0x99; 512]);
    assert_eq!(status, VIRTIO_BLK_S_IOERR);
    transport
        .device_mut()
        .release_extra_volume()
        .expect("release ro");
    assert!(transport.device().is_placeholder());
}

#[test]
#[cfg(unix)]
fn release_extra_volume_drops_file_lock_for_both_rw_and_ro_backends() {
    use std::fs::TryLockError;

    let mut dev =
        BlockDevice::extra_volume_placeholder(SERIAL, TransferShape::Undeclared).expect("built");
    for read_only in [false, true] {
        let tmp = tempfile::NamedTempFile::new().unwrap();
        let owned = tmp.reopen().unwrap();
        owned.set_len(16 * 4096).unwrap();
        owned.try_lock().unwrap();
        let probe = tmp.reopen().unwrap();

        dev.attach_extra_volume(Box::new(FileBackend::new(owned, read_only).unwrap()))
            .expect("attach file");
        assert!(matches!(probe.try_lock(), Err(TryLockError::WouldBlock)));
        assert_eq!(dev.is_read_only(), read_only);
        assert_eq!(dev.capacity_sectors(), 16 * 8);

        dev.release_extra_volume()
            .expect("release file without failing ro sync_durable");
        assert!(dev.is_placeholder());
        assert_eq!(dev.capacity_sectors(), 8);
        probe.try_lock().expect("lock released after detach");
    }
}

#[test]
fn extra_volume_block_state_round_trips_and_rejects_non_extra_role_calls() {
    let dev =
        BlockDevice::extra_volume_placeholder(SERIAL, TransferShape::Declared).expect("built");
    let state = BlockState::capture(&dev);
    let raw = state.to_bytes();
    assert_eq!(raw[13], 3);
    let decoded = BlockState::from_bytes(&raw).expect("decode");
    assert_eq!(decoded, state);
    assert_eq!(decoded.apply(&dev), Ok(()));

    let mut bad_role = raw;
    bad_role[13] = 4;
    assert_eq!(
        BlockState::from_bytes(&bad_role),
        Err(DeviceStateError::Malformed)
    );

    let mut durable = BlockDevice::new(
        BlockRole::DurableVolume,
        Box::new(MemoryBackend::zeroed(8, false)),
        512,
        SERIAL,
        TransferShape::Undeclared,
    )
    .expect("durable");
    assert_eq!(
        durable.attach_extra_volume(Box::new(MemoryBackend::zeroed(8, false))),
        Err(BlockConfigError::RoleMismatch)
    );
    assert!(durable.release_extra_volume().is_err());
}
