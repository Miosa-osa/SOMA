//! Unit tests for `virtio-net` checksum, TSO4/TSO6 GSO, 1024-entry rings, and hostile TX headers.

mod rx_merge;

use super::backend::{LoopbackBackend, LoopbackHandle};
use super::frame::{MAX_FRAME_LEN, VIRTIO_NET_HDR_LEN};
use super::offload::{
    MAX_GSO_FRAME_LEN, NET_OFFLOAD_FEATURES, NET_OFFLOAD_QUEUE_MAX, NetOffloads,
    VIRTIO_NET_F_GUEST_TSO4, VIRTIO_NET_F_HOST_TSO4, VIRTIO_NET_HDR_F_DATA_VALID,
    VIRTIO_NET_HDR_F_NEEDS_CSUM, VIRTIO_NET_HDR_GSO_TCPV4, VIRTIO_NET_HDR_GSO_TCPV6, VirtioNetHdr,
};
use super::tests::{MAC, frame, transmit};
use super::*;
use crate::virtio::device::{ActivateError, VIRTIO_F_VERSION_1, VirtioDevice};
use crate::virtio::devices::harness::GuestRig;
use crate::virtio::transport::MmioTransport;

pub(super) fn boot_offload(
    vnet_hdr: bool,
    features: u64,
) -> (GuestRig, MmioTransport<NetDevice>, LoopbackHandle) {
    let backend = LoopbackBackend::default().with_vnet_hdr(vnet_hdr);
    let handle = backend.handle();
    let mut device = NetDevice::with_offloads(Box::new(backend), MAC, NetOffloads::Enabled);
    device.set_link(true);
    let rig = GuestRig::new(&[128, 128]);
    let mut t = MmioTransport::new(device).expect("transport");
    rig.init(&mut t, features);
    (rig, t, handle)
}

#[test]
fn offload_device_exposes_1024_rings_and_enforces_feature_dependencies() {
    let mut dev = NetDevice::with_offloads(
        Box::new(LoopbackBackend::default()),
        MAC,
        NetOffloads::Enabled,
    );
    assert_eq!(dev.queue_max_sizes(), &NET_OFFLOAD_QUEUE_MAX);
    assert_eq!(dev.feature_allowlist(), NET_OFFLOAD_FEATURES);
    assert_eq!(
        dev.activate(VIRTIO_F_VERSION_1 | VIRTIO_NET_F_HOST_TSO4),
        Err(ActivateError::UnsupportedFeatures {
            negotiated: VIRTIO_F_VERSION_1 | VIRTIO_NET_F_HOST_TSO4,
        }),
        "HOST_TSO4 without CSUM must be refused"
    );
    assert_eq!(
        dev.activate(VIRTIO_F_VERSION_1 | VIRTIO_NET_F_GUEST_TSO4),
        Err(ActivateError::UnsupportedFeatures {
            negotiated: VIRTIO_F_VERSION_1 | VIRTIO_NET_F_GUEST_TSO4,
        }),
        "GUEST_TSO4 without GUEST_CSUM must be refused"
    );
    assert_eq!(dev.activate(NET_OFFLOAD_FEATURES), Ok(()));
}

#[test]
fn tx_passes_64k_tso4_and_tso6_superpackets_with_vnet_hdr_intact() {
    let (mut rig, mut t, host) = boot_offload(true, NET_OFFLOAD_FEATURES);
    let hdr4 = VirtioNetHdr {
        flags: VIRTIO_NET_HDR_F_NEEDS_CSUM,
        gso_type: VIRTIO_NET_HDR_GSO_TCPV4,
        hdr_len: 54,
        gso_size: 1448,
        csum_start: 34,
        csum_offset: 16,
        num_buffers: 0,
    };
    let payload4 = frame(32_768, 0xab);
    assert_eq!(
        transmit(&mut rig, &mut t, &hdr4.to_bytes(), &payload4),
        Ok(true)
    );
    let hdr6 = VirtioNetHdr {
        flags: VIRTIO_NET_HDR_F_NEEDS_CSUM,
        gso_type: VIRTIO_NET_HDR_GSO_TCPV6,
        hdr_len: 74,
        gso_size: 1428,
        csum_start: 54,
        csum_offset: 16,
        num_buffers: 0,
    };
    let payload6 = frame(MAX_GSO_FRAME_LEN, 0xcd);
    assert_eq!(
        transmit(&mut rig, &mut t, &hdr6.to_bytes(), &payload6),
        Ok(true)
    );
    let sent = host.take_sent();
    assert_eq!(sent.len(), 2);
    assert_eq!(&sent[0][..VIRTIO_NET_HDR_LEN], &hdr4.to_bytes());
    assert_eq!(&sent[0][VIRTIO_NET_HDR_LEN..], &payload4);
    assert_eq!(&sent[1][..VIRTIO_NET_HDR_LEN], &hdr6.to_bytes());
    assert_eq!(&sent[1][VIRTIO_NET_HDR_LEN..], &payload6);
    assert_eq!(t.device().counters().tx_ok, 2);
}

#[test]
fn tx_rejects_hostile_offload_headers_and_bounds_overflows() {
    let (mut rig, mut t, _) = boot_offload(true, NET_OFFLOAD_FEATURES);
    let pkt = frame(100, 0x55);
    let bad_headers = [
        VirtioNetHdr {
            num_buffers: 1,
            ..VirtioNetHdr::default()
        },
        VirtioNetHdr {
            flags: VIRTIO_NET_HDR_F_DATA_VALID,
            ..VirtioNetHdr::default()
        },
        VirtioNetHdr {
            flags: VIRTIO_NET_HDR_F_NEEDS_CSUM,
            csum_start: u16::MAX,
            csum_offset: 10,
            ..VirtioNetHdr::default()
        },
        VirtioNetHdr {
            flags: VIRTIO_NET_HDR_F_NEEDS_CSUM,
            csum_start: 99,
            csum_offset: 0,
            ..VirtioNetHdr::default()
        },
        VirtioNetHdr {
            gso_type: VIRTIO_NET_HDR_GSO_TCPV4,
            gso_size: 1448,
            hdr_len: 54,
            ..VirtioNetHdr::default()
        },
        VirtioNetHdr {
            flags: VIRTIO_NET_HDR_F_NEEDS_CSUM,
            gso_type: VIRTIO_NET_HDR_GSO_TCPV4,
            gso_size: 0,
            hdr_len: 54,
            csum_start: 34,
            csum_offset: 16,
            num_buffers: 0,
        },
        VirtioNetHdr {
            flags: VIRTIO_NET_HDR_F_NEEDS_CSUM,
            gso_type: VIRTIO_NET_HDR_GSO_TCPV4,
            gso_size: 1448,
            hdr_len: 101,
            csum_start: 34,
            csum_offset: 16,
            num_buffers: 0,
        },
        VirtioNetHdr {
            flags: VIRTIO_NET_HDR_F_NEEDS_CSUM,
            gso_type: 3,
            gso_size: 1448,
            hdr_len: 42,
            csum_start: 34,
            csum_offset: 6,
            num_buffers: 0,
        },
    ];
    for hdr in bad_headers {
        transmit(&mut rig, &mut t, &hdr.to_bytes(), &pkt).expect("service");
    }
    let too_big_plain = frame(MAX_FRAME_LEN + 1, 0x11);
    transmit(&mut rig, &mut t, &[0; VIRTIO_NET_HDR_LEN], &too_big_plain).expect("service");
    assert_eq!(t.device().counters().tx_ok, 0);
    assert_eq!(t.device().counters().tx_dropped, 9);
    assert!(t.is_active());
}
