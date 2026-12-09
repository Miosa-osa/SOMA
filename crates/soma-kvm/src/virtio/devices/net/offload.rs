//! `VirtIO` 1.2 network offload feature sets, header encoding, and hostile-input checks.
//!
//! Machine contracts V1 to V6 offer only `VIRTIO_NET_F_MAC` with 256-entry rings and 1514-byte
//! frames so existing snapshots restore with identical feature bits and queue limits. Contract V7
//! enables checksum, TCP segmentation offload (IPv4 and IPv6), mergeable receive buffers, and
//! 1024-entry rings while keeping the exact 12-byte `virtio_net_hdr_v1` layout.

mod header;

pub use header::{VirtioNetHdr, prepare_rx_header, validate_tx_header};

use crate::virtio::device::VIRTIO_F_VERSION_1;
use crate::virtio::queue::chain::ChainLimits;

use super::frame::{MAX_FRAME_LEN, VIRTIO_NET_HDR_LEN};
use super::{MAX_RX_CHAIN_BYTES, NET_FEATURES, NET_QUEUE_MAX, VIRTIO_NET_F_MAC};

/// Feature: device handles packets with partial checksum.
pub const VIRTIO_NET_F_CSUM: u64 = 1 << 0;
/// Feature: driver handles packets with partial checksum.
pub const VIRTIO_NET_F_GUEST_CSUM: u64 = 1 << 1;
/// Feature: driver can receive `TSOv4` segments.
pub const VIRTIO_NET_F_GUEST_TSO4: u64 = 1 << 7;
/// Feature: driver can receive `TSOv6` segments.
pub const VIRTIO_NET_F_GUEST_TSO6: u64 = 1 << 8;
/// Feature: device can receive `TSOv4` segments.
pub const VIRTIO_NET_F_HOST_TSO4: u64 = 1 << 11;
/// Feature: device can receive `TSOv6` segments.
pub const VIRTIO_NET_F_HOST_TSO6: u64 = 1 << 12;
/// Feature: driver can merge receive buffers across descriptor chains.
pub const VIRTIO_NET_F_MRG_RXBUF: u64 = 1 << 15;

/// Feature allowlist when hardware-assisted TAP offloads and mergeable RX buffers are enabled.
pub const NET_OFFLOAD_FEATURES: u64 = VIRTIO_F_VERSION_1
    | VIRTIO_NET_F_MAC
    | VIRTIO_NET_F_CSUM
    | VIRTIO_NET_F_GUEST_CSUM
    | VIRTIO_NET_F_GUEST_TSO4
    | VIRTIO_NET_F_GUEST_TSO6
    | VIRTIO_NET_F_HOST_TSO4
    | VIRTIO_NET_F_HOST_TSO6
    | VIRTIO_NET_F_MRG_RXBUF;

/// Queue maximum sizes when network offloads are enabled (4x deeper RX/TX rings).
pub const NET_OFFLOAD_QUEUE_MAX: [u16; 2] = [1024, 1024];

/// Largest GSO/TSO Ethernet frame accepted: Ethernet header plus 65,535-byte IP datagram (rounded
/// to 65,550 bytes so header + frame is 65,562 bytes, matching QEMU/Firecracker `virtio-net`).
pub const MAX_GSO_FRAME_LEN: usize = 65_550;

/// Header flag: packet needs L4 checksum completion at `csum_start + csum_offset`.
pub const VIRTIO_NET_HDR_F_NEEDS_CSUM: u8 = 1;
/// Header flag: packet checksum has already been verified (RX only).
pub const VIRTIO_NET_HDR_F_DATA_VALID: u8 = 2;

/// Header GSO type: unsegmented frame.
pub const VIRTIO_NET_HDR_GSO_NONE: u8 = 0;
/// Header GSO type: IPv4 TCP segmentation offload.
pub const VIRTIO_NET_HDR_GSO_TCPV4: u8 = 1;
/// Header GSO type: IPv6 TCP segmentation offload.
pub const VIRTIO_NET_HDR_GSO_TCPV6: u8 = 4;

/// Whether a [`super::NetDevice`] offers the high-throughput offload surface.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum NetOffloads {
    /// Legacy V1-V6 surface: `VIRTIO_NET_F_MAC` only, 256-entry rings, 1514-byte frames.
    #[default]
    Disabled,
    /// V7 surface: checksum + TSO4/TSO6 + mergeable RX buffers + 1024-entry rings.
    Enabled,
}

impl NetOffloads {
    /// Feature allowlist for this offload mode.
    #[must_use]
    pub const fn features(self) -> u64 {
        match self {
            Self::Disabled => NET_FEATURES,
            Self::Enabled => NET_OFFLOAD_FEATURES,
        }
    }

    /// Queue maximum sizes for this offload mode.
    #[must_use]
    pub const fn queue_max_sizes(self) -> &'static [u16] {
        match self {
            Self::Disabled => &NET_QUEUE_MAX,
            Self::Enabled => &NET_OFFLOAD_QUEUE_MAX,
        }
    }

    /// Descriptor-chain caps for the transmit queue.
    #[must_use]
    pub const fn tx_limits(self) -> ChainLimits {
        let max_frame = match self {
            Self::Disabled => MAX_FRAME_LEN,
            Self::Enabled => MAX_GSO_FRAME_LEN,
        };
        ChainLimits {
            max_descriptors: 256,
            max_bytes: (VIRTIO_NET_HDR_LEN + max_frame) as u64,
        }
    }

    /// Descriptor-chain caps for the receive queue.
    #[must_use]
    pub const fn rx_limits(self) -> ChainLimits {
        let max_bytes = match self {
            Self::Disabled => MAX_RX_CHAIN_BYTES,
            Self::Enabled => (VIRTIO_NET_HDR_LEN + MAX_GSO_FRAME_LEN) as u64,
        };
        ChainLimits {
            max_descriptors: 256,
            max_bytes,
        }
    }
}

/// Checks `VirtIO` 1.2 section 5.1.3.1 feature dependencies.
#[must_use]
pub const fn feature_dependencies_ok(negotiated: u64) -> bool {
    let host_tso = negotiated & (VIRTIO_NET_F_HOST_TSO4 | VIRTIO_NET_F_HOST_TSO6) != 0;
    let guest_tso = negotiated & (VIRTIO_NET_F_GUEST_TSO4 | VIRTIO_NET_F_GUEST_TSO6) != 0;
    (!host_tso || negotiated & VIRTIO_NET_F_CSUM != 0)
        && (!guest_tso || negotiated & VIRTIO_NET_F_GUEST_CSUM != 0)
}
