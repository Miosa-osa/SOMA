//! The 12-byte `virtio_net_hdr_v1` and Ethernet frame bounds.
//!
//! When no offload feature is negotiated, every header field the guest sends must be zero, except
//! `num_buffers`, which means nothing on transmit and is ignored, and
//! every frame is one complete Ethernet frame within 14..=1514 bytes. When checksum or TSO
//! offloads are negotiated, header fields are validated against the frame length and the
//! negotiated feature mask before any byte reaches the backend.

use std::fmt;

use crate::virtio::devices::segments::read_readable;
use crate::virtio::guest_memory::{GuestMemory, GuestMemoryError};
use crate::virtio::queue::chain::DescriptorChain;

use super::offload::{
    MAX_GSO_FRAME_LEN, VIRTIO_NET_F_HOST_TSO4, VIRTIO_NET_F_HOST_TSO6, VirtioNetHdr,
    validate_tx_header,
};

/// Length of `virtio_net_hdr_v1` (fixed 12 bytes in `VirtIO` 1.2).
pub const VIRTIO_NET_HDR_LEN: usize = 12;
/// Smallest frame accepted: one Ethernet header.
pub const MIN_FRAME_LEN: usize = 14;
/// Largest unsegmented frame accepted: 1500-byte MTU plus the Ethernet header.
pub const MAX_FRAME_LEN: usize = 1514;

/// Why a transmit chain was dropped; carries lengths only.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FrameError {
    /// Fewer than header plus minimum frame readable bytes.
    TooShort { len: u64 },
    /// More than header plus maximum frame readable bytes.
    TooLong { len: u64 },
    /// A transmit chain must be device-readable only.
    WritableSegment,
    /// A header field violates the negotiated offload contract or packet bounds.
    HeaderNonZero,
    /// The validated header could not be read.
    Memory(GuestMemoryError),
}

impl fmt::Display for FrameError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "network frame rejected: {self:?}")
    }
}

impl std::error::Error for FrameError {}

/// Validates a legacy (no-offload) transmit chain and returns the frame length after the header.
///
/// # Errors
/// Returns the typed rejection; the caller drops the chain with a counter.
pub fn validate_tx<M: GuestMemory + ?Sized>(
    mem: &M,
    chain: &DescriptorChain,
) -> Result<usize, FrameError> {
    validate_tx_for(mem, chain, 0).map(|(_, frame_len)| frame_len)
}

/// Validates a transmit chain against `negotiated` features and returns `(header, frame_len)`.
///
/// # Errors
/// Returns the typed rejection; the caller drops the chain with a counter.
pub fn validate_tx_for<M: GuestMemory + ?Sized>(
    mem: &M,
    chain: &DescriptorChain,
    negotiated: u64,
) -> Result<(VirtioNetHdr, usize), FrameError> {
    if chain.writable_len() != 0 {
        return Err(FrameError::WritableSegment);
    }
    let len = chain.readable_len();
    let max_frame = if negotiated & (VIRTIO_NET_F_HOST_TSO4 | VIRTIO_NET_F_HOST_TSO6) != 0 {
        MAX_GSO_FRAME_LEN
    } else {
        MAX_FRAME_LEN
    };
    let min = u64::try_from(VIRTIO_NET_HDR_LEN + MIN_FRAME_LEN).unwrap_or(u64::MAX);
    let max = u64::try_from(VIRTIO_NET_HDR_LEN + max_frame).unwrap_or(u64::MAX);
    if len < min {
        return Err(FrameError::TooShort { len });
    }
    if len > max {
        return Err(FrameError::TooLong { len });
    }
    let mut header = [0u8; VIRTIO_NET_HDR_LEN];
    read_readable(mem, chain, 0, &mut header).map_err(FrameError::Memory)?;
    let hdr_len = u64::try_from(VIRTIO_NET_HDR_LEN).unwrap_or(u64::MAX);
    let frame_len = usize::try_from(len - hdr_len).map_err(|_| FrameError::TooLong { len })?;
    let parsed = validate_tx_header(header, frame_len, negotiated)?;
    Ok((parsed, frame_len))
}

/// Whether an unsegmented received frame length is deliverable.
#[must_use]
pub const fn rx_frame_ok(len: usize) -> bool {
    len >= MIN_FRAME_LEN && len <= MAX_FRAME_LEN
}

/// Whether a received frame length is deliverable given whether guest TSO is negotiated.
#[must_use]
pub const fn rx_frame_ok_for(len: usize, allow_gso: bool) -> bool {
    let max = if allow_gso {
        MAX_GSO_FRAME_LEN
    } else {
        MAX_FRAME_LEN
    };
    len >= MIN_FRAME_LEN && len <= max
}
