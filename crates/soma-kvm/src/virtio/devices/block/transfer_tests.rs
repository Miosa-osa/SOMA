//! What the block device advertises about request size, and what it does with a request that
//! crosses the limit it enforces.

use super::backend::MemoryBackend;
use super::request::*;
use super::tests::{SERIAL, boot, run};
use super::*;
use crate::virtio::queue::violation::QueueViolationKind;

/// A device that declares the largest request it answers, as machine contract version 2 does.
fn declared(role: BlockRole, sectors: usize) -> BlockDevice {
    let backend = MemoryBackend::zeroed(sectors, role == BlockRole::ImmutableRoot);
    BlockDevice::new(
        role,
        Box::new(backend),
        512,
        SERIAL,
        TransferShape::Declared,
    )
    .expect("device")
}

fn advertised(device: &BlockDevice) -> (u32, u32) {
    let mut raw = [0u8; BLOCK_CONFIG_LEN];
    device.read_config(0, &mut raw).expect("config");
    let size_max = u32::from_le_bytes(raw[8..12].try_into().expect("four bytes"));
    let seg_max = u32::from_le_bytes(raw[12..16].try_into().expect("four bytes"));
    (size_max, seg_max)
}

#[test]
fn a_request_past_a_mebibyte_is_served_on_one_data_segment() {
    // The kernel's own default is 1280 KiB of request. The device used to cap a request at a
    // mebibyte while advertising nothing at all, so the walker dropped a transfer the driver
    // considered legal, the driver waited on a completion that never came, and every later
    // `sync` in that sandbox waited with it.
    let len = 1280 * 1024;
    let sector = 0;
    let (mut rig, mut t) = boot(BlockRole::PrivateOverlay, 4096);
    let payload = vec![0x5a_u8; len];
    let (status, used, _) = run(
        &mut rig,
        &mut t,
        VIRTIO_BLK_T_OUT,
        sector,
        Some((u32::try_from(len).expect("small"), false, &payload)),
    );
    assert_eq!((status, used), (VIRTIO_BLK_S_OK, 1));

    let (status, used, data) = run(
        &mut rig,
        &mut t,
        VIRTIO_BLK_T_IN,
        sector,
        Some((u32::try_from(len).expect("small"), true, &[])),
    );
    assert_eq!(
        (status, used),
        (VIRTIO_BLK_S_OK, u32::try_from(len).expect("small") + 1)
    );
    assert_eq!(rig.read(data, 8), payload[..8].to_vec());
}

#[test]
fn a_request_past_the_protocol_limit_is_answered_and_the_queue_keeps_running() {
    // The refusal belongs to the parser, which answers with a status byte, and not to the
    // walker, which can only drop the chain. A dropped chain is a driver waiting forever, so
    // the walker's cap sits above the parser's limit and this request reaches the parser.
    let len = u32::try_from(MAX_REQUEST_BYTES + 512).expect("small");
    let (mut rig, mut t) = boot(BlockRole::PrivateOverlay, 16384);
    let oversized = vec![0u8; usize::try_from(len).expect("fits")];
    let (status, used, _) = run(
        &mut rig,
        &mut t,
        VIRTIO_BLK_T_OUT,
        0,
        Some((len, false, &oversized)),
    );
    assert_eq!((status, used), (VIRTIO_BLK_S_IOERR, 1));
    assert_eq!(t.device().counters().malformed, 1);
    assert_eq!(
        t.queue(0)
            .expect("queue")
            .violations()
            .count(QueueViolationKind::Chain),
        0,
        "the walker accepted the chain; the parser answered it"
    );

    // And the queue is still usable: the next request runs.
    let (status, used, _) = run(
        &mut rig,
        &mut t,
        VIRTIO_BLK_T_OUT,
        0,
        Some((512, false, &[7u8; 512])),
    );
    assert_eq!((status, used), (VIRTIO_BLK_S_OK, 1));
    assert!(t.is_active());
}

#[test]
fn the_declared_shape_advertises_the_largest_request_it_answers() {
    let device = declared(BlockRole::PrivateOverlay, 8);
    assert_ne!(device.features() & VIRTIO_BLK_F_SIZE_MAX, 0);
    assert_ne!(device.features() & VIRTIO_BLK_F_SEG_MAX, 0);
    let (size_max, seg_max) = advertised(&device);
    assert_eq!(size_max, TRANSFER_SIZE_MAX);
    assert_eq!(seg_max, TRANSFER_SEG_MAX);
    assert_eq!(
        u64::from(size_max) * u64::from(seg_max),
        MAX_REQUEST_BYTES,
        "a driver that respects both fields can reach MAX_REQUEST_BYTES without exceeding it"
    );
}

#[test]
fn multi_segment_scatter_gather_write_and_read_round_trip() {
    use crate::virtio::devices::harness::Seg;

    let (mut rig, mut t) = boot(BlockRole::PrivateOverlay, 64);
    let mut header = [0u8; 16];
    header[0..4].copy_from_slice(&VIRTIO_BLK_T_OUT.to_le_bytes());
    header[8..16].copy_from_slice(&2_u64.to_le_bytes());
    let header_addr = rig.alloc(&header);

    // Four scattered 512-byte segments (2 KiB total) in a single virtio-blk write chain.
    let mut write_segs = vec![Seg {
        addr: header_addr,
        len: 16,
        writable: false,
    }];
    for idx in 0..4_u8 {
        let addr = rig.alloc(&[idx + 1; 512]);
        write_segs.push(Seg {
            addr,
            len: 512,
            writable: false,
        });
    }
    let write_status = rig.alloc_zeroed(1);
    write_segs.push(Seg {
        addr: write_status,
        len: 1,
        writable: true,
    });
    rig.submit(0, &write_segs);
    let report = crate::virtio::devices::service::service_queue(&mut t, &rig.mem, 0, 8).unwrap();
    assert_eq!(report.completed, 1);
    assert_eq!(rig.read(write_status, 1)[0], VIRTIO_BLK_S_OK);

    // Read all four scattered segments back in one multi-segment read chain.
    header[0..4].copy_from_slice(&VIRTIO_BLK_T_IN.to_le_bytes());
    let read_header = rig.alloc(&header);
    let mut read_segs = vec![Seg {
        addr: read_header,
        len: 16,
        writable: false,
    }];
    let mut read_addrs = Vec::with_capacity(4);
    for _ in 0..4 {
        let addr = rig.alloc_zeroed(512);
        read_addrs.push(addr);
        read_segs.push(Seg {
            addr,
            len: 512,
            writable: true,
        });
    }
    let read_status = rig.alloc_zeroed(1);
    read_segs.push(Seg {
        addr: read_status,
        len: 1,
        writable: true,
    });
    rig.submit(0, &read_segs);
    let report = crate::virtio::devices::service::service_queue(&mut t, &rig.mem, 0, 8).unwrap();
    assert_eq!(report.completed, 1);
    assert_eq!(rig.read(read_status, 1)[0], VIRTIO_BLK_S_OK);
    for (idx, addr) in read_addrs.into_iter().enumerate() {
        let byte = u8::try_from(idx + 1).expect("small");
        assert_eq!(rig.read(addr, 512), vec![byte; 512]);
    }
}

#[test]
fn the_undeclared_shape_offers_exactly_the_certified_allowlist() {
    // A snapshot of the version 1 allowlist, every bit named. The digest of the device surface
    // hashes this number, so a version 1 snapshot may only be restored onto a machine whose
    // block devices offer it unchanged. `VIRTIO_F_VERSION_1` is bit 32.
    assert_eq!(
        BlockRole::ImmutableRoot.features(TransferShape::Undeclared),
        (1 << 32) | VIRTIO_BLK_F_RO | VIRTIO_BLK_F_BLK_SIZE
    );
    assert_eq!(
        BlockRole::PrivateOverlay.features(TransferShape::Undeclared),
        (1 << 32) | VIRTIO_BLK_F_BLK_SIZE | VIRTIO_BLK_F_FLUSH
    );
    let device = BlockDevice::new(
        BlockRole::ImmutableRoot,
        Box::new(MemoryBackend::zeroed(8, true)),
        512,
        SERIAL,
        TransferShape::Undeclared,
    )
    .expect("device");
    assert_eq!(advertised(&device), (0, 0));
}
