//! The host side of the single stream connection: bounded byte buffers in
//! both directions with credit accounting, exposed to the future control
//! owner as [`HostEndpoint`].

use std::collections::VecDeque;
use std::io::Read as _;

use super::credit::{Credit, CreditError, HOST_BUF_ALLOC};
use super::packet::{VSOCK_SHUTDOWN_RCV, VSOCK_SHUTDOWN_SEND};

/// Largest number of host-written bytes waiting to be sent to the guest (2 MiB so pipelined
/// file writes can queue multiple chunks without blocking).
pub const HOST_TX_BUFFER: usize = 2 << 20;

/// Upper bound on unadvertised consumed bytes before emitting a standalone
/// `VSOCK_OP_CREDIT_UPDATE` (512 KiB for peers whose effective window is >= 2 MiB).
///
/// The actual per-connection threshold is [`HostEndpoint::credit_update_threshold`], which scales
/// down to a quarter of `min(HOST_BUF_ALLOC, peer_buf_alloc)` so guests whose kernel caps TX
/// credit at `min(peer_buf_alloc, local_buf_alloc)` (Linux CVE-2026-23086, 256 KiB default on
/// `v12` guests) never stall waiting for credit. Any outgoing `RW`, `SHUTDOWN`, or
/// `CREDIT_REQUEST` reply also advertises the latest `fwd_cnt` immediately.
pub const CREDIT_UPDATE_THRESHOLD: u32 = HOST_BUF_ALLOC / 4;

/// Progress of a host-initiated orderly shutdown.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum HostShutdown {
    None,
    Requested,
    Sent,
}

/// One accepted stream connection as seen by the host.
#[derive(Clone, Debug)]
pub struct HostEndpoint {
    peer_port: u32,
    generation: u32,
    credit: Credit,
    last_advertised_fwd_cnt: u32,
    from_guest: VecDeque<u8>,
    to_guest: VecDeque<u8>,
    open: bool,
    /// Peer shutdown flags in protocol encoding (`RCV`, `SEND`).
    peer_shutdown: u32,
    host_shutdown: HostShutdown,
    credit_update_due: bool,
}

impl HostEndpoint {
    pub(super) fn accept(
        peer_port: u32,
        generation: u32,
        buf_alloc: u32,
        fwd_cnt: u32,
    ) -> Result<Self, CreditError> {
        Ok(Self {
            peer_port,
            generation,
            credit: Credit::new(buf_alloc, fwd_cnt)?,
            last_advertised_fwd_cnt: 0,
            from_guest: VecDeque::new(),
            to_guest: VecDeque::new(),
            open: true,
            peer_shutdown: 0,
            host_shutdown: HostShutdown::None,
            credit_update_due: false,
        })
    }

    /// Copies buffered guest bytes into `buf`; returns the count, zero at
    /// end of stream or when nothing is buffered (see [`Self::at_eof`]).
    pub fn read(&mut self, buf: &mut [u8]) -> usize {
        let count = self.from_guest.read(buf).unwrap_or(0);
        if count > 0 {
            self.credit
                .consumed(u32::try_from(count).unwrap_or(u32::MAX));
            let (_, fwd_cnt) = self.credit.local_fields();
            if fwd_cnt.wrapping_sub(self.last_advertised_fwd_cnt) >= self.credit_update_threshold()
            {
                self.credit_update_due = true;
            }
        }
        count
    }

    /// Dynamic coalescing threshold for standalone credit updates on this connection.
    ///
    /// Linux `virtio_vsock` caps a socket's effective TX window at `min(peer_buf_alloc,
    /// local_buf_alloc)`. Scaling the threshold to a quarter of the smaller advertised buffer
    /// keeps both `v12` guests (256 KiB default -> 64 KiB threshold) and `v13` guests (4 MiB
    /// buffer -> 512 KiB threshold) flowing without deadlock.
    #[must_use]
    pub fn credit_update_threshold(&self) -> u32 {
        let effective_window = HOST_BUF_ALLOC.min(self.credit.peer_buf_alloc());
        (effective_window / 4).clamp(1, CREDIT_UPDATE_THRESHOLD)
    }

    /// Marks a standalone credit update due if any consumed bytes remain unadvertised and no
    /// update is already queued, returning whether the device thread must be woken.
    ///
    /// Called immediately before the host blocks waiting for more guest bytes so that a guest
    /// with any TX window can never stall waiting for sub-threshold credit.
    pub const fn flush_credit_if_unadvertised(&mut self) -> bool {
        if !self.open || self.credit_update_due {
            return false;
        }
        if self.credit.local_fields().1 == self.last_advertised_fwd_cnt {
            return false;
        }
        self.credit_update_due = true;
        true
    }

    /// Queues host bytes for the guest; returns how many were accepted,
    /// bounded by [`HOST_TX_BUFFER`] and refused once the peer or host closed
    /// the send direction.
    pub fn write(&mut self, bytes: &[u8]) -> usize {
        if !self.open
            || self.peer_shutdown & VSOCK_SHUTDOWN_RCV != 0
            || self.host_shutdown != HostShutdown::None
        {
            return 0;
        }
        let room = HOST_TX_BUFFER.saturating_sub(self.to_guest.len());
        let take = bytes.len().min(room);
        self.to_guest.extend(&bytes[..take]);
        take
    }

    /// Requests an orderly shutdown of both directions; the device sends
    /// `SHUTDOWN` once queued data has drained.
    pub const fn shutdown(&mut self) {
        if matches!(self.host_shutdown, HostShutdown::None) {
            self.host_shutdown = HostShutdown::Requested;
        }
    }

    /// Whether the connection is still established.
    #[must_use]
    pub const fn is_open(&self) -> bool {
        self.open
    }

    /// Whether the guest will send no more and everything buffered was read.
    #[must_use]
    pub fn at_eof(&self) -> bool {
        (self.peer_shutdown & VSOCK_SHUTDOWN_SEND != 0 || !self.open) && self.from_guest.is_empty()
    }

    /// Bytes readable right now.
    #[must_use]
    pub fn pending_read(&self) -> usize {
        self.from_guest.len()
    }

    /// Bytes written by the host and not yet sent.
    #[must_use]
    pub fn pending_write(&self) -> usize {
        self.to_guest.len()
    }

    /// Whether a standalone credit update packet is due for delivery to the guest.
    #[must_use]
    pub const fn credit_update_due(&self) -> bool {
        self.credit_update_due
    }

    #[must_use]
    pub const fn peer_port(&self) -> u32 {
        self.peer_port
    }

    /// Connection generation; bumps on every accept, reset, and restore.
    #[must_use]
    pub const fn generation(&self) -> u32 {
        self.generation
    }

    pub(super) fn update_peer_credit(
        &mut self,
        buf_alloc: u32,
        fwd_cnt: u32,
    ) -> Result<(), CreditError> {
        self.credit.update_peer(buf_alloc, fwd_cnt)
    }

    pub(super) fn push_from_guest(&mut self, bytes: &[u8]) -> Result<(), CreditError> {
        let len =
            u32::try_from(bytes.len()).map_err(|_| CreditError::Exceeded { len: u32::MAX })?;
        self.credit.accept_rx(len)?;
        self.from_guest.extend(bytes);
        Ok(())
    }

    /// Appends up to `max` bytes to send into `out`, bounded by peer credit, and returns the count.
    pub(super) fn take_to_guest_into(&mut self, max: usize, out: &mut Vec<u8>) -> usize {
        let free = usize::try_from(self.credit.peer_free()).unwrap_or(usize::MAX);
        let take = max.min(free).min(self.to_guest.len());
        let (first, second) = self.to_guest.as_slices();
        let from_first = take.min(first.len());
        out.extend_from_slice(&first[..from_first]);
        let from_second = take - from_first;
        if from_second > 0 {
            out.extend_from_slice(&second[..from_second]);
        }
        self.to_guest.drain(..take);
        self.credit.sent(u32::try_from(take).unwrap_or(u32::MAX));
        self.mark_credit_advertised();
        take
    }

    pub(super) fn can_send_data(&self) -> bool {
        self.open && !self.to_guest.is_empty() && self.credit.peer_free() > 0
    }

    pub(super) const fn local_credit(&self) -> (u32, u32) {
        self.credit.local_fields()
    }

    pub(super) const fn mark_credit_advertised(&mut self) {
        self.last_advertised_fwd_cnt = self.credit.local_fields().1;
        self.credit_update_due = false;
    }

    pub(super) const fn peer_shutdown(&mut self, flags: u32) {
        self.peer_shutdown |= flags & (VSOCK_SHUTDOWN_RCV | VSOCK_SHUTDOWN_SEND);
    }

    pub(super) const fn peer_fully_shut(&self) -> bool {
        self.peer_shutdown == VSOCK_SHUTDOWN_RCV | VSOCK_SHUTDOWN_SEND
    }

    /// Whether the device should send `SHUTDOWN` now: requested, not yet
    /// sent, and no host data waits.
    pub(super) fn shutdown_ready(&self) -> bool {
        self.open && self.host_shutdown == HostShutdown::Requested && self.to_guest.is_empty()
    }

    pub(super) const fn mark_shutdown_sent(&mut self) {
        self.host_shutdown = HostShutdown::Sent;
        self.mark_credit_advertised();
    }

    pub(super) fn close(&mut self) {
        self.open = false;
        self.to_guest.clear();
    }
}
