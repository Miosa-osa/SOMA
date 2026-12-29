//! Tests for unlocked file-backed block batch execution and reset-epoch fencing.

use std::io::{Seek, Write};

use crate::virtio::{
    devices::{
        block::{
            BlockDevice, BlockRole, TransferShape,
            backend::FileBackend,
            batch::{complete_block_batch, pop_block_batch},
            request::{VIRTIO_BLK_S_OK, VIRTIO_BLK_T_IN, VIRTIO_BLK_T_OUT},
            tests::SERIAL,
        },
        harness::{GuestRig, Seg},
    },
    transport::{
        MmioTransport,
        registers::{AccessWidth, REG_STATUS},
    },
};

fn boot_file_backed() -> (
    GuestRig,
    MmioTransport<BlockDevice>,
    tempfile::NamedTempFile,
) {
    let mut temp = tempfile::NamedTempFile::new().expect("temp file");
    temp.write_all(&vec![0u8; 32 * 512]).expect("zero disk");
    temp.rewind().expect("rewind");
    let file = temp.reopen().expect("reopen");
    let backend = FileBackend::new(file, false).expect("file backend");
    let device = BlockDevice::new(
        BlockRole::PrivateOverlay,
        Box::new(backend),
        512,
        SERIAL,
        TransferShape::Declared,
    )
    .expect("device");
    let features = device.features();
    let mut transport = MmioTransport::new(device).expect("transport");
    let rig = GuestRig::new(&[16]);
    rig.init(&mut transport, features);
    (rig, transport, temp)
}

#[test]
fn unlocked_block_batch_round_trips_multi_segment_file_io() {
    let (mut rig, mut transport, _temp) = boot_file_backed();
    let mut header = [0u8; 16];
    header[0..4].copy_from_slice(&VIRTIO_BLK_T_OUT.to_le_bytes());
    header[8..16].copy_from_slice(&4_u64.to_le_bytes());
    let hdr = rig.alloc(&header);
    let p1 = rig.alloc(&[0xab; 512]);
    let p2 = rig.alloc(&[0xcd; 512]);
    let status = rig.alloc_zeroed(1);
    rig.submit(
        0,
        &[
            Seg {
                addr: hdr,
                len: 16,
                writable: false,
            },
            Seg {
                addr: p1,
                len: 512,
                writable: false,
            },
            Seg {
                addr: p2,
                len: 512,
                writable: false,
            },
            Seg {
                addr: status,
                len: 1,
                writable: true,
            },
        ],
    );

    let batch = pop_block_batch(&mut transport, &rig.mem, 8)
        .expect("pop")
        .expect("file-backed batch");
    let mut scratch = Vec::new();
    let mut ranges = Vec::new();
    let executed = batch.execute(&rig.mem, &mut scratch, &mut ranges);
    let report = complete_block_batch(&mut transport, &rig.mem, executed).expect("complete");
    assert_eq!(report.completed, 1);
    assert!(report.interrupt);
    assert_eq!(rig.read(status, 1)[0], VIRTIO_BLK_S_OK);

    header[0..4].copy_from_slice(&VIRTIO_BLK_T_IN.to_le_bytes());
    let rhdr = rig.alloc(&header);
    let r1 = rig.alloc_zeroed(512);
    let r2 = rig.alloc_zeroed(512);
    let rstatus = rig.alloc_zeroed(1);
    rig.submit(
        0,
        &[
            Seg {
                addr: rhdr,
                len: 16,
                writable: false,
            },
            Seg {
                addr: r1,
                len: 512,
                writable: true,
            },
            Seg {
                addr: r2,
                len: 512,
                writable: true,
            },
            Seg {
                addr: rstatus,
                len: 1,
                writable: true,
            },
        ],
    );
    let batch = pop_block_batch(&mut transport, &rig.mem, 8)
        .expect("pop")
        .expect("file-backed batch");
    let executed = batch.execute(&rig.mem, &mut scratch, &mut ranges);
    let report = complete_block_batch(&mut transport, &rig.mem, executed).expect("complete");
    assert_eq!(report.completed, 1);
    assert_eq!(rig.read(rstatus, 1)[0], VIRTIO_BLK_S_OK);
    assert_eq!(rig.read(r1, 512), vec![0xab; 512]);
    assert_eq!(rig.read(r2, 512), vec![0xcd; 512]);
}

#[test]
fn stale_block_batch_is_discarded_after_mid_flight_device_reset() {
    let (mut rig, mut transport, _temp) = boot_file_backed();
    let mut header = [0u8; 16];
    header[0..4].copy_from_slice(&VIRTIO_BLK_T_IN.to_le_bytes());
    let hdr = rig.alloc(&header);
    let buf = rig.alloc_zeroed(512);
    let status = rig.alloc_zeroed(1);
    rig.submit(
        0,
        &[
            Seg {
                addr: hdr,
                len: 16,
                writable: false,
            },
            Seg {
                addr: buf,
                len: 512,
                writable: true,
            },
            Seg {
                addr: status,
                len: 1,
                writable: true,
            },
        ],
    );

    let batch = pop_block_batch(&mut transport, &rig.mem, 8)
        .expect("pop")
        .expect("file-backed batch");
    let mut scratch = Vec::new();
    let mut ranges = Vec::new();
    let executed = batch.execute(&rig.mem, &mut scratch, &mut ranges);

    // Reset and re-initialize the transport before completion commits.
    transport
        .write(REG_STATUS, AccessWidth::U32, 0, &rig.mem)
        .expect("reset");
    let features = transport.device().features();
    rig.init(&mut transport, features);

    let report = complete_block_batch(&mut transport, &rig.mem, executed).expect("discarded");
    assert_eq!(report.completed, 0);
    assert!(!report.interrupt);
}

#[cfg(target_os = "linux")]
#[test]
fn a_write_a_full_host_disk_refuses_is_counted_as_lost() {
    use crate::virtio::devices::block::request::VIRTIO_BLK_S_IOERR;
    // The kernel answers every write to this device as a disk with no room left does.
    let full = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/full")
        .expect("/dev/full");
    let (mut rig, mut transport, _temp) = boot_file_backed();
    let mut header = [0u8; 16];
    header[0..4].copy_from_slice(&VIRTIO_BLK_T_OUT.to_le_bytes());
    let hdr = rig.alloc(&header);
    let data = rig.alloc(&[0xab; 512]);
    let status = rig.alloc_zeroed(1);
    rig.submit(
        0,
        &[
            Seg::readable(hdr, 16),
            Seg::readable(data, 512),
            Seg::writable(status, 1),
        ],
    );

    let mut batch = pop_block_batch(&mut transport, &rig.mem, 8)
        .expect("pop")
        .expect("file-backed batch");
    batch.target.file = std::sync::Arc::new(full);
    let executed = batch.execute(&rig.mem, &mut Vec::new(), &mut Vec::new());
    complete_block_batch(&mut transport, &rig.mem, executed).expect("complete");

    assert_eq!(rig.read(status, 1)[0], VIRTIO_BLK_S_IOERR);
    assert_eq!(transport.device().counters().lost_writes, 1);
}
