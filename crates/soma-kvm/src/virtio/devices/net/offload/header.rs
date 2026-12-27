//! `virtio_net_hdr_v1` wire encoding and hostile-header validation for TX and RX offloads.

use super::super::frame::{FrameError, MAX_FRAME_LEN, VIRTIO_NET_HDR_LEN};
use super::{
    MAX_GSO_FRAME_LEN, VIRTIO_NET_F_CSUM, VIRTIO_NET_F_GUEST_CSUM, VIRTIO_NET_F_GUEST_TSO4,
    VIRTIO_NET_F_GUEST_TSO6, VIRTIO_NET_F_HOST_TSO4, VIRTIO_NET_F_HOST_TSO6,
    VIRTIO_NET_HDR_F_DATA_VALID, VIRTIO_NET_HDR_F_NEEDS_CSUM, VIRTIO_NET_HDR_GSO_NONE,
    VIRTIO_NET_HDR_GSO_TCPV4, VIRTIO_NET_HDR_GSO_TCPV6,
};

const TX_OFFLOAD_BITS: u64 = VIRTIO_NET_F_CSUM | VIRTIO_NET_F_HOST_TSO4 | VIRTIO_NET_F_HOST_TSO6;

/// Decoded 12-byte `virtio_net_hdr_v1` (`VirtIO` 1.2 section 5.1.6).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct VirtioNetHdr {
    pub flags: u8,
    pub gso_type: u8,
    pub hdr_len: u16,
    pub gso_size: u16,
    pub csum_start: u16,
    pub csum_offset: u16,
    pub num_buffers: u16,
}

impl VirtioNetHdr {
    /// Decodes a little-endian 12-byte header.
    #[must_use]
    pub const fn from_bytes(raw: [u8; VIRTIO_NET_HDR_LEN]) -> Self {
        Self {
            flags: raw[0],
            gso_type: raw[1],
            hdr_len: u16::from_le_bytes([raw[2], raw[3]]),
            gso_size: u16::from_le_bytes([raw[4], raw[5]]),
            csum_start: u16::from_le_bytes([raw[6], raw[7]]),
            csum_offset: u16::from_le_bytes([raw[8], raw[9]]),
            num_buffers: u16::from_le_bytes([raw[10], raw[11]]),
        }
    }

    /// Encodes the header into its 12-byte little-endian wire layout.
    #[must_use]
    pub const fn to_bytes(self) -> [u8; VIRTIO_NET_HDR_LEN] {
        let [h0, h1] = self.hdr_len.to_le_bytes();
        let [g0, g1] = self.gso_size.to_le_bytes();
        let [s0, s1] = self.csum_start.to_le_bytes();
        let [o0, o1] = self.csum_offset.to_le_bytes();
        let [n0, n1] = self.num_buffers.to_le_bytes();
        [
            self.flags,
            self.gso_type,
            h0,
            h1,
            g0,
            g1,
            s0,
            s1,
            o0,
            o1,
            n0,
            n1,
        ]
    }

    /// Whether this header carries any checksum or GSO offload metadata.
    #[must_use]
    pub const fn has_offload(self) -> bool {
        self.flags != 0 || self.gso_type != VIRTIO_NET_HDR_GSO_NONE
    }
}

/// Validates a guest-supplied transmit header against `frame_len` and `negotiated` features.
///
/// `num_buffers` has no meaning on transmit and is returned as zero whatever the guest wrote.
/// Linux clears it only when it negotiated `MRG_RXBUF`; without that the two bytes are whatever
/// was in the packet's headroom, which is not zero while the guest's neighbour entry is stale.
///
/// # Errors
/// Returns [`FrameError::HeaderNonZero`] when a header field violates the negotiated contract
/// or checksum/GSO bounds exceed `frame_len`.
pub fn validate_tx_header(
    raw: [u8; VIRTIO_NET_HDR_LEN],
    frame_len: usize,
    negotiated: u64,
) -> Result<VirtioNetHdr, FrameError> {
    if negotiated & TX_OFFLOAD_BITS == 0 {
        if raw[..10] != [0u8; 10] {
            return Err(FrameError::HeaderNonZero);
        }
        return Ok(VirtioNetHdr::default());
    }
    let hdr = VirtioNetHdr {
        num_buffers: 0,
        ..VirtioNetHdr::from_bytes(raw)
    };
    if hdr.flags & !VIRTIO_NET_HDR_F_NEEDS_CSUM != 0 {
        return Err(FrameError::HeaderNonZero);
    }
    let needs_csum = hdr.flags & VIRTIO_NET_HDR_F_NEEDS_CSUM != 0;
    if needs_csum {
        if negotiated & VIRTIO_NET_F_CSUM == 0 || !csum_in_bounds(hdr, frame_len) {
            return Err(FrameError::HeaderNonZero);
        }
    } else if hdr.csum_start != 0 || hdr.csum_offset != 0 {
        return Err(FrameError::HeaderNonZero);
    }
    match hdr.gso_type {
        VIRTIO_NET_HDR_GSO_NONE => {
            if hdr.gso_size != 0 || frame_len > MAX_FRAME_LEN {
                return Err(FrameError::HeaderNonZero);
            }
        }
        VIRTIO_NET_HDR_GSO_TCPV4 => {
            if negotiated & VIRTIO_NET_F_HOST_TSO4 == 0
                || !needs_csum
                || hdr.gso_size == 0
                || usize::from(hdr.hdr_len) > frame_len
            {
                return Err(FrameError::HeaderNonZero);
            }
        }
        VIRTIO_NET_HDR_GSO_TCPV6 => {
            if negotiated & VIRTIO_NET_F_HOST_TSO6 == 0
                || !needs_csum
                || hdr.gso_size == 0
                || usize::from(hdr.hdr_len) > frame_len
            {
                return Err(FrameError::HeaderNonZero);
            }
        }
        _ => return Err(FrameError::HeaderNonZero),
    }
    Ok(hdr)
}

/// Validates and sanitizes an inbound backend `virtio_net_hdr_v1` for delivery to the guest.
///
/// Returns `None` when the backend delivered an offload the guest did not negotiate or a frame
/// outside negotiated bounds.
#[must_use]
pub fn prepare_rx_header(
    raw: [u8; VIRTIO_NET_HDR_LEN],
    frame_len: usize,
    negotiated: u64,
) -> Option<VirtioNetHdr> {
    let mut hdr = VirtioNetHdr::from_bytes(raw);
    hdr.num_buffers = 0;
    if hdr.flags & !(VIRTIO_NET_HDR_F_NEEDS_CSUM | VIRTIO_NET_HDR_F_DATA_VALID) != 0 {
        return None;
    }
    let guest_csum = negotiated & VIRTIO_NET_F_GUEST_CSUM != 0;
    if hdr.flags & VIRTIO_NET_HDR_F_NEEDS_CSUM != 0
        && (!guest_csum || !csum_in_bounds(hdr, frame_len))
    {
        return None;
    }
    if !guest_csum {
        // `DATA_VALID` indicates an already-valid checksum; clear it when the guest did not
        // negotiate `GUEST_CSUM` so legacy drivers see an all-zero header.
        hdr.flags &= !VIRTIO_NET_HDR_F_DATA_VALID;
        hdr.csum_start = 0;
        hdr.csum_offset = 0;
    }
    match hdr.gso_type {
        VIRTIO_NET_HDR_GSO_NONE => {
            if frame_len > MAX_FRAME_LEN {
                return None;
            }
            if !guest_csum {
                hdr.hdr_len = 0;
                hdr.gso_size = 0;
            }
        }
        VIRTIO_NET_HDR_GSO_TCPV4 => {
            if negotiated & VIRTIO_NET_F_GUEST_TSO4 == 0
                || hdr.gso_size == 0
                || frame_len > MAX_GSO_FRAME_LEN
                || usize::from(hdr.hdr_len) > frame_len
            {
                return None;
            }
        }
        VIRTIO_NET_HDR_GSO_TCPV6 => {
            if negotiated & VIRTIO_NET_F_GUEST_TSO6 == 0
                || hdr.gso_size == 0
                || frame_len > MAX_GSO_FRAME_LEN
                || usize::from(hdr.hdr_len) > frame_len
            {
                return None;
            }
        }
        _ => return None,
    }
    Some(hdr)
}

fn csum_in_bounds(hdr: VirtioNetHdr, frame_len: usize) -> bool {
    usize::from(hdr.csum_start)
        .checked_add(usize::from(hdr.csum_offset))
        .and_then(|pos| pos.checked_add(2))
        .is_some_and(|end| end <= frame_len)
}
