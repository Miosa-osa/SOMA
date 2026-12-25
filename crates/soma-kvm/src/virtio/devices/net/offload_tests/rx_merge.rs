//! Mergeable RX buffer, legacy `IFF_VNET_HDR` interoperability, and snapshot isolation tests.

use super::super::backend::LoopbackBackend;
use super::super::frame::VIRTIO_NET_HDR_LEN;
use super::super::offload::{
    NET_OFFLOAD_FEATURES, NetOffloads, VIRTIO_NET_F_CSUM, VIRTIO_NET_F_MRG_RXBUF,
    VIRTIO_NET_HDR_F_DATA_VALID, VIRTIO_NET_HDR_F_NEEDS_CSUM, VIRTIO_NET_HDR_GSO_NONE,
    VIRTIO_NET_HDR_GSO_TCPV4, VirtioNetHdr,
};
use super::super::rx::deliver_rx;
use super::super::tests::{MAC, frame, post_rx, transmit};
use super::super::{NET_FEATURES, NET_RX_QUEUE, NetDevice};
use super::boot_offload;
use crate::virtio::device::{DeviceStateError, VirtioDevice};
use crate::virtio::devices::harness::GuestRig;
use crate::virtio::transport::MmioTransport;

#[test]
fn mrg_rxbuf_merges_64k_gso_segment_and_sets_num_buffers() {
    let (mut rig, mut t, host) = boot_offload(true, NET_OFFLOAD_FEATURES);
    let hdr = VirtioNetHdr {
        flags: VIRTIO_NET_HDR_F_NEEDS_CSUM,
        gso_type: VIRTIO_NET_HDR_GSO_TCPV4,
        hdr_len: 54,
        gso_size: 1448,
        csum_start: 34,
        csum_offset: 16,
        num_buffers: 0,
    };
    let mut frame_bytes = frame(20_000, 0x33);
    for (idx, byte) in frame_bytes.iter_mut().enumerate() {
        *byte = u8::try_from(idx % 251).expect("mod");
    }
    let mut wire = Vec::with_capacity(VIRTIO_NET_HDR_LEN + frame_bytes.len());
    wire.extend_from_slice(&hdr.to_bytes());
    wire.extend_from_slice(&frame_bytes);
    host.push_inbound(&wire);

    // Post six 4096-byte guest RX buffers (20,012 bytes needs 5 buffers).
    let buffers: Vec<u64> = (0..6).map(|_| post_rx(&mut rig, 4096)).collect();
    let report = deliver_rx(&mut t, &rig.mem, 8).expect("deliver");
    assert_eq!(report.completed, 5);
    assert!(report.interrupt);
    assert_eq!(t.device().counters().rx_ok, 1);
    assert_eq!(rig.used_idx(NET_RX_QUEUE), 5);

    let mut reassembled = Vec::new();
    for (i, addr) in buffers.iter().take(5).enumerate() {
        let used = rig
            .used_elem(NET_RX_QUEUE, u16::try_from(i).expect("u16"))
            .1;
        let expected_len = if i < 4 { 4096 } else { 20_012 - 4 * 4096 };
        assert_eq!(used, expected_len);
        reassembled.extend_from_slice(&rig.read(*addr, usize::try_from(used).expect("usize")));
    }
    let delivered_hdr = VirtioNetHdr::from_bytes(
        reassembled[..VIRTIO_NET_HDR_LEN]
            .try_into()
            .expect("header"),
    );
    assert_eq!(delivered_hdr.num_buffers, 5);
    assert_eq!(delivered_hdr.flags, VIRTIO_NET_HDR_F_NEEDS_CSUM);
    assert_eq!(delivered_hdr.gso_type, VIRTIO_NET_HDR_GSO_TCPV4);
    assert_eq!(&reassembled[VIRTIO_NET_HDR_LEN..], &frame_bytes);
}

#[test]
fn mrg_rxbuf_short_ring_holds_the_frame_until_the_driver_posts_more() {
    let (mut rig, mut t, host) = boot_offload(true, NET_OFFLOAD_FEATURES);
    let hdr = VirtioNetHdr {
        flags: VIRTIO_NET_HDR_F_NEEDS_CSUM,
        gso_type: VIRTIO_NET_HDR_GSO_TCPV4,
        hdr_len: 54,
        gso_size: 1448,
        csum_start: 34,
        csum_offset: 16,
        num_buffers: 0,
    };
    let big_payload = frame(10_000, 0xaa);
    let mut big = hdr.to_bytes().to_vec();
    big.extend_from_slice(&big_payload);
    host.push_inbound(&big);
    let small_payload = frame(200, 0x77);
    let mut small = [0u8; VIRTIO_NET_HDR_LEN].to_vec();
    small.extend_from_slice(&small_payload);
    host.push_inbound(&small);

    // Only two 4096-byte buffers (8192 < 10012): nothing is completed and nothing is lost.
    let mut buffers = vec![post_rx(&mut rig, 4096), post_rx(&mut rig, 4096)];
    let starved = deliver_rx(&mut t, &rig.mem, 8).expect("deliver");
    assert!(starved.rx_starved);
    assert_eq!(starved.completed, 0);
    assert_eq!(rig.used_idx(NET_RX_QUEUE), 0);

    // After a refill the held frame is delivered first, intact, and the next frame follows it.
    buffers.push(post_rx(&mut rig, 4096));
    buffers.push(post_rx(&mut rig, 4096));
    let ok = deliver_rx(&mut t, &rig.mem, 8).expect("deliver");
    assert_eq!(ok.completed, 4);
    assert_eq!(t.device().counters().rx_dropped, 0);
    assert_eq!(t.device().counters().rx_ok, 2);
    let mut reassembled = Vec::new();
    for (slot, addr) in (0u16..).zip(&buffers[..3]) {
        let used = rig.used_elem(NET_RX_QUEUE, slot).1;
        reassembled.extend_from_slice(&rig.read(*addr, usize::try_from(used).expect("usize")));
    }
    assert_eq!(reassembled[10..12], 3_u16.to_le_bytes());
    assert_eq!(&reassembled[VIRTIO_NET_HDR_LEN..], &big_payload);
    assert_eq!(rig.used_elem(NET_RX_QUEUE, 3).1, 212);
    assert_eq!(rig.read(buffers[3] + 12, 200), small_payload);
}

#[test]
fn a_frame_the_merge_limit_can_never_place_is_dropped_and_the_next_one_is_delivered() {
    let (mut rig, mut t, host) = boot_offload(true, NET_OFFLOAD_FEATURES);
    let hdr = VirtioNetHdr {
        flags: VIRTIO_NET_HDR_F_NEEDS_CSUM,
        gso_type: VIRTIO_NET_HDR_GSO_TCPV4,
        hdr_len: 54,
        gso_size: 1448,
        csum_start: 34,
        csum_offset: 16,
        num_buffers: 0,
    };
    let mut big = hdr.to_bytes().to_vec();
    big.extend_from_slice(&frame(10_000, 0xaa));
    host.push_inbound(&big);
    let small_payload = frame(60, 0x77);
    let mut small = [0u8; VIRTIO_NET_HDR_LEN].to_vec();
    small.extend_from_slice(&small_payload);
    host.push_inbound(&small);

    // One buffer more than a frame may be merged over, so the limit ends the search and not an
    // empty ring, which would be a reason to hold the frame.
    let buffers: Vec<u64> = (0..65).map(|_| post_rx(&mut rig, 100)).collect();
    let report = deliver_rx(&mut t, &rig.mem, 8).expect("deliver");
    assert!(!report.rx_starved);
    assert_eq!(report.completed, 1);
    assert_eq!(t.device().counters().rx_dropped, 1);
    assert_eq!(t.device().counters().rx_ok, 1);
    assert_eq!(rig.used_elem(NET_RX_QUEUE, 0).1, 72);
    assert_eq!(rig.read(buffers[0] + 12, 60), small_payload);
}

#[test]
fn a_held_frame_discarded_by_a_lowered_link_is_counted_as_dropped() {
    let (mut rig, mut t, host) = boot_offload(true, NET_OFFLOAD_FEATURES);
    let hdr = VirtioNetHdr {
        flags: VIRTIO_NET_HDR_F_NEEDS_CSUM,
        gso_type: VIRTIO_NET_HDR_GSO_TCPV4,
        hdr_len: 54,
        gso_size: 1448,
        csum_start: 34,
        csum_offset: 16,
        num_buffers: 0,
    };
    let mut big = hdr.to_bytes().to_vec();
    big.extend_from_slice(&frame(10_000, 0xaa));
    host.push_inbound(&big);
    post_rx(&mut rig, 4096);
    let starved = deliver_rx(&mut t, &rig.mem, 8).expect("deliver");
    assert!(starved.rx_starved);
    assert_eq!(t.device().counters().rx_dropped, 0);

    // The frame already left the backend, so losing it here must show in the counters.
    t.device_mut().set_link(false);
    assert_eq!(t.device().counters().rx_dropped, 1);
    t.device_mut().set_link(true);
    post_rx(&mut rig, 4096);
    assert_eq!(
        deliver_rx(&mut t, &rig.mem, 8).expect("deliver").completed,
        0
    );
    assert_eq!(t.device().counters().rx_ok, 0);
}

#[test]
fn legacy_device_with_vnet_hdr_backend_stays_compatible_and_drops_unnegotiated_offloads() {
    let backend = LoopbackBackend::default().with_vnet_hdr(true);
    let host = backend.handle();
    let mut device = NetDevice::new(Box::new(backend), MAC);
    device.set_link(true);
    let mut rig = GuestRig::new(&[32, 32]);
    let mut t = MmioTransport::new(device).expect("transport");
    rig.init(&mut t, NET_FEATURES);

    // TX prefixes the 12-byte zero header onto the vnet_hdr TAP.
    let tx_pkt = frame(64, 0x42);
    assert_eq!(transmit(&mut rig, &mut t, &[0; 12], &tx_pkt), Ok(true));
    let sent = host.take_sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(&sent[0][..12], &[0u8; 12]);
    assert_eq!(&sent[0][12..], &tx_pkt);

    // RX drops NEEDS_CSUM / TSO packets, and clears DATA_VALID on plain frames.
    let mut needs_csum = VirtioNetHdr {
        flags: VIRTIO_NET_HDR_F_NEEDS_CSUM,
        csum_start: 34,
        csum_offset: 16,
        ..VirtioNetHdr::default()
    }
    .to_bytes()
    .to_vec();
    needs_csum.extend_from_slice(&frame(100, 0x11));
    host.push_inbound(&needs_csum);

    let mut data_valid = VirtioNetHdr {
        flags: VIRTIO_NET_HDR_F_DATA_VALID,
        gso_type: VIRTIO_NET_HDR_GSO_NONE,
        ..VirtioNetHdr::default()
    }
    .to_bytes()
    .to_vec();
    let ok_frame = frame(100, 0x22);
    data_valid.extend_from_slice(&ok_frame);
    host.push_inbound(&data_valid);

    let rx_buf = post_rx(&mut rig, 2048);
    let report = deliver_rx(&mut t, &rig.mem, 8).expect("deliver");
    assert_eq!(report.completed, 1);
    assert_eq!(t.device().counters().rx_dropped, 1);
    assert_eq!(t.device().counters().rx_ok, 1);
    assert_eq!(rig.read(rx_buf, 12), [0u8; 12]);
    assert_eq!(rig.read(rx_buf + 12, 100), ok_frame);
}

#[test]
fn snapshot_state_separates_legacy_and_offload_devices() {
    let legacy = NetDevice::new(Box::new(LoopbackBackend::default()), MAC);
    let offload = NetDevice::with_offloads(
        Box::new(LoopbackBackend::default()),
        MAC,
        NetOffloads::Enabled,
    );
    let legacy_raw = legacy.snapshot_state();
    let offload_raw = offload.snapshot_state();
    assert_ne!(legacy_raw, offload_raw);

    let mut restore_legacy = NetDevice::new(Box::new(LoopbackBackend::default()), [0; 6]);
    let mut restore_offload = NetDevice::with_offloads(
        Box::new(LoopbackBackend::default()),
        [0; 6],
        NetOffloads::Enabled,
    );
    assert_eq!(restore_legacy.restore_state(&legacy_raw), Ok(()));
    assert_eq!(
        restore_legacy.restore_state(&offload_raw),
        Err(DeviceStateError::Incompatible)
    );
    assert_eq!(restore_offload.restore_state(&offload_raw), Ok(()));
    assert_eq!(
        restore_offload.restore_state(&legacy_raw),
        Err(DeviceStateError::Incompatible)
    );
    let _ = (VIRTIO_NET_F_CSUM, VIRTIO_NET_F_MRG_RXBUF);
}
