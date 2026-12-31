//! Host-to-guest packet selection for [`VsockDevice`]: queued control
//! packets first, then a pending orderly shutdown, then credit-bounded data,
//! then a coalesced credit update.

use super::connection::HostEndpoint;
use super::credit::HOST_BUF_ALLOC;
use super::packet::{
    HOST_CID, SOMA_CONTROL_PORT, VSOCK_HDR_LEN, VSOCK_OP_CREDIT_UPDATE, VSOCK_OP_RW,
    VSOCK_OP_SHUTDOWN, VSOCK_SHUTDOWN_RCV, VSOCK_SHUTDOWN_SEND, VSOCK_TYPE_STREAM, VsockHeader,
};
use super::{EVENT_LIMITS, MAX_OUTBOUND_PACKETS, PACKET_LIMITS, VSOCK_EVENT_QUEUE, VsockDevice};
use crate::virtio::queue::chain::ChainLimits;

/// A queued host-to-guest control packet.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Outbound {
    pub src_port: u32,
    pub op: u16,
    pub dst_port: u32,
    pub flags: u32,
}

impl VsockDevice {
    pub(super) fn has_outbound(&self) -> bool {
        let wants = |endpoint: &HostEndpoint| {
            endpoint.can_send_data()
                || endpoint.shutdown_ready()
                || (endpoint.is_open() && endpoint.credit_update_due())
        };
        !self.outbound.is_empty()
            || self.endpoint.as_ref().is_some_and(wants)
            || self
                .streams
                .iter()
                .any(|stream| stream.endpoint.as_ref().is_some_and(wants))
    }

    /// Queues a packet from `src_port` to the guest; dropped when the queue is full.
    pub(super) fn queue(&mut self, src_port: u32, op: u16, dst_port: u32, flags: u32) {
        if self.outbound.len() < MAX_OUTBOUND_PACKETS {
            self.outbound.push_back(Outbound {
                src_port,
                op,
                dst_port,
                flags,
            });
        }
    }

    /// Serializes the next packet for the guest (with at most `cap` payload bytes) directly into
    /// `self.rx_scratch`, avoiding per-packet heap allocations.
    ///
    /// Queued control packets go first, then the control connection, then the streams in
    /// rotation, so a busy stream can never delay a command and no stream starves another.
    pub(super) fn fill_next_outbound(&mut self, cap: usize) -> Option<&[u8]> {
        if let Some(control) = self.outbound.pop_front() {
            let credit = self.credit_and_advertise(control.src_port);
            let mut header = self.blank_header(control.src_port, credit);
            header.op = control.op;
            header.dst_port = control.dst_port;
            header.flags = control.flags;
            self.rx_scratch.clear();
            self.rx_scratch.extend_from_slice(&header.to_bytes());
            self.count_rx_packet();
            return Some(&self.rx_scratch);
        }
        if let Some(endpoint) = self.endpoint.as_mut() {
            let guest_cid = self.guest_cid;
            if fill_for_endpoint(
                endpoint,
                guest_cid,
                SOMA_CONTROL_PORT,
                cap,
                &mut self.rx_scratch,
            ) {
                self.count_rx_packet();
                return Some(&self.rx_scratch);
            }
        }
        let count = self.streams.len();
        let guest_cid = self.guest_cid;
        for step in 0..count {
            let index = (self.next_stream + step) % count;
            let host_port = self.streams[index].host_port;
            let Some(endpoint) = self.streams[index].endpoint.as_mut() else {
                continue;
            };
            if fill_for_endpoint(endpoint, guest_cid, host_port, cap, &mut self.rx_scratch) {
                self.next_stream = (index + 1) % count;
                self.count_rx_packet();
                return Some(&self.rx_scratch);
            }
        }
        None
    }

    /// Serializes the next queued transport event into `self.rx_scratch`.
    pub(super) fn fill_next_event(&mut self) -> Option<&[u8]> {
        let event = self.events.pop_front()?;
        self.rx_scratch.clear();
        self.rx_scratch.extend_from_slice(&event.to_le_bytes());
        Some(&self.rx_scratch)
    }

    /// The credit fields of the connection a queued packet belongs to, marking them advertised.
    fn credit_and_advertise(&mut self, src_port: u32) -> (u32, u32) {
        let endpoint = if src_port == SOMA_CONTROL_PORT {
            self.endpoint.as_mut()
        } else {
            self.streams
                .iter_mut()
                .find(|stream| stream.host_port == src_port)
                .and_then(|stream| stream.endpoint.as_mut())
        };
        endpoint.map_or((HOST_BUF_ALLOC, 0), |ep| {
            let credit = ep.local_credit();
            ep.mark_credit_advertised();
            credit
        })
    }

    const fn blank_header(&self, src_port: u32, credit: (u32, u32)) -> VsockHeader {
        VsockHeader {
            src_cid: HOST_CID,
            dst_cid: self.guest_cid,
            src_port,
            dst_port: 0,
            len: 0,
            ty: VSOCK_TYPE_STREAM,
            op: 0,
            flags: 0,
            buf_alloc: credit.0,
            fwd_cnt: credit.1,
        }
    }

    pub(super) const fn chain_limits_for(queue: u16) -> ChainLimits {
        if queue == VSOCK_EVENT_QUEUE {
            EVENT_LIMITS
        } else {
            PACKET_LIMITS
        }
    }

    pub(super) const fn count_rx_dropped(&mut self) {
        self.counters.rx_dropped = self.counters.rx_dropped.saturating_add(1);
    }

    pub(super) const fn count_rx_packet(&mut self) {
        self.counters.rx_packets = self.counters.rx_packets.saturating_add(1);
    }
}

/// Writes the next packet for one endpoint directly into `out`: shutdown, then credit-bounded
/// data, then a coalesced credit update.
fn fill_for_endpoint(
    endpoint: &mut HostEndpoint,
    guest_cid: u64,
    src_port: u32,
    cap: usize,
    out: &mut Vec<u8>,
) -> bool {
    let dst_port = endpoint.peer_port();
    let mut header = VsockHeader {
        src_cid: HOST_CID,
        dst_cid: guest_cid,
        src_port,
        dst_port,
        len: 0,
        ty: VSOCK_TYPE_STREAM,
        op: 0,
        flags: 0,
        buf_alloc: 0,
        fwd_cnt: 0,
    };
    if endpoint.shutdown_ready() {
        endpoint.mark_shutdown_sent();
        let credit = endpoint.local_credit();
        header.op = VSOCK_OP_SHUTDOWN;
        header.flags = VSOCK_SHUTDOWN_RCV | VSOCK_SHUTDOWN_SEND;
        header.buf_alloc = credit.0;
        header.fwd_cnt = credit.1;
        out.clear();
        out.extend_from_slice(&header.to_bytes());
        return true;
    }
    if endpoint.can_send_data() && cap > 0 {
        out.clear();
        out.resize(VSOCK_HDR_LEN, 0);
        let written = endpoint.take_to_guest_into(cap, out);
        let credit = endpoint.local_credit();
        header.op = VSOCK_OP_RW;
        header.len = u32::try_from(written).unwrap_or(u32::MAX);
        header.buf_alloc = credit.0;
        header.fwd_cnt = credit.1;
        out[..VSOCK_HDR_LEN].copy_from_slice(&header.to_bytes());
        return true;
    }
    if endpoint.is_open() && endpoint.credit_update_due() {
        endpoint.mark_credit_advertised();
        let credit = endpoint.local_credit();
        header.op = VSOCK_OP_CREDIT_UPDATE;
        header.buf_alloc = credit.0;
        header.fwd_cnt = credit.1;
        out.clear();
        out.extend_from_slice(&header.to_bytes());
        return true;
    }
    false
}
