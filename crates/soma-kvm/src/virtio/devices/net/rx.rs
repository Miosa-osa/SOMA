//! Bounded delivery of received frames into guest receive buffers.
//!
//! The loop checks that the driver has posted a buffer before reading from the backend, so a
//! frame is read only when a chain is available and no chain is popped while the backend is idle.
//! When `VIRTIO_NET_F_MRG_RXBUF` is negotiated, large GSO segments are scattered across as many
//! receive chains as needed, writing `num_buffers` into the first chain's 12-byte header; if the
//! guest ring runs short mid-packet, the available cursor is rewound so no guest descriptors are
//! leaked or partially completed, and the frame is held for the next delivery instead of being
//! dropped. One `SeqCst` notification check is issued per batch.

mod merge;

use super::frame::{MAX_FRAME_LEN, VIRTIO_NET_HDR_LEN, rx_frame_ok, rx_frame_ok_for};
use super::offload::{
    MAX_GSO_FRAME_LEN, VIRTIO_NET_F_GUEST_TSO4, VIRTIO_NET_F_GUEST_TSO6, VIRTIO_NET_F_MRG_RXBUF,
    prepare_rx_header,
};
use super::{NET_RX_QUEUE, NetDevice};
use crate::virtio::devices::segments::write_writable;
use crate::virtio::devices::service::{DeviceFault, ServiceError, ServiceReport};
use crate::virtio::guest_memory::GuestMemory;
use crate::virtio::queue::violation::QueueViolation;
use crate::virtio::transport::MmioTransport;
use crate::virtio::transport::violation::TransportViolation;
use merge::deliver_mergeable;

enum ReadOutcome {
    Ready(usize),
    Idle,
    Dropped,
}

/// Delivers at most `budget` frames while the link is up and buffers exist.
///
/// # Errors
/// Returns why delivery stopped; the transport is already marked on faults.
pub fn deliver_rx<M: GuestMemory + ?Sized>(
    transport: &mut MmioTransport<NetDevice>,
    mem: &M,
    budget: u32,
) -> Result<ServiceReport, ServiceError> {
    if !transport.is_active() {
        return Err(ServiceError::Transport(
            TransportViolation::NotifyBeforeDriverOk,
        ));
    }
    let mut report = ServiceReport::default();
    let mut exhausted = true;
    for _ in 0..budget {
        let Some((ring, device)) = transport.queue_and_device_mut(NET_RX_QUEUE) else {
            return Err(ServiceError::Transport(
                TransportViolation::NotifyOutOfRange {
                    index: u64::from(NET_RX_QUEUE),
                },
            ));
        };
        if !device.link_up() {
            report.rx_starved = true;
            exhausted = false;
            break;
        }
        match ring.pending(mem) {
            Ok(0) => {
                report.rx_starved = true;
                exhausted = false;
                break;
            }
            Ok(_) => {}
            Err(violation) => {
                transport.set_needs_reset();
                return Err(ServiceError::Queue(violation));
            }
        }
        let negotiated = device.negotiated_features();
        // A frame the ring could not hold last time goes first; the backend is not read again
        // until it is placed.
        let read = match device.take_held_rx() {
            Some(total) => Ok(ReadOutcome::Ready(total)),
            None => read_validated_packet(device, negotiated),
        };
        let total = match read {
            Ok(ReadOutcome::Ready(total)) => total,
            Ok(ReadOutcome::Idle) => {
                exhausted = false;
                break;
            }
            Ok(ReadOutcome::Dropped) => {
                device.count_rx_dropped();
                continue;
            }
            Err(()) => {
                transport.set_needs_reset();
                return Err(ServiceError::Fault(DeviceFault::Backend));
            }
        };
        if negotiated & VIRTIO_NET_F_MRG_RXBUF != 0 {
            if !deliver_mergeable(transport, mem, total, &mut report)? {
                exhausted = false;
                break;
            }
        } else if !deliver_single(transport, mem, total, &mut report)? {
            exhausted = false;
            break;
        }
    }
    if report.completed > 0 {
        match transport.finish_used_batch(NET_RX_QUEUE, mem) {
            Ok(notify) => report.interrupt = notify,
            Err(violation) => {
                transport.set_needs_reset();
                return Err(ServiceError::Transport(violation));
            }
        }
    }
    report.exhausted = exhausted;
    Ok(report)
}

fn read_validated_packet(device: &mut NetDevice, negotiated: u64) -> Result<ReadOutcome, ()> {
    let allow_gso = negotiated & (VIRTIO_NET_F_GUEST_TSO4 | VIRTIO_NET_F_GUEST_TSO6) != 0;
    let vnet_hdr = device.backend_has_vnet_hdr();
    let max_frame = if allow_gso || vnet_hdr {
        MAX_GSO_FRAME_LEN
    } else {
        MAX_FRAME_LEN
    };
    // One spare byte so an oversized frame is observed rather than silently truncated by TAP.
    let capacity = VIRTIO_NET_HDR_LEN + max_frame + 1;
    let offset = if vnet_hdr { 0 } else { VIRTIO_NET_HDR_LEN };
    let Some(read_len) = device.receive_into_scratch(capacity, offset)? else {
        return Ok(ReadOutcome::Idle);
    };
    if !vnet_hdr {
        if !rx_frame_ok(read_len) {
            return Ok(ReadOutcome::Dropped);
        }
        return Ok(ReadOutcome::Ready(VIRTIO_NET_HDR_LEN + read_len));
    }
    if read_len < VIRTIO_NET_HDR_LEN {
        return Ok(ReadOutcome::Dropped);
    }
    let frame_len = read_len - VIRTIO_NET_HDR_LEN;
    if !rx_frame_ok_for(frame_len, allow_gso) {
        return Ok(ReadOutcome::Dropped);
    }
    let scratch = device.rx_scratch_mut();
    let mut raw_hdr = [0u8; VIRTIO_NET_HDR_LEN];
    raw_hdr.copy_from_slice(&scratch[..VIRTIO_NET_HDR_LEN]);
    let Some(sanitized) = prepare_rx_header(raw_hdr, frame_len, negotiated) else {
        return Ok(ReadOutcome::Dropped);
    };
    scratch[..VIRTIO_NET_HDR_LEN].copy_from_slice(&sanitized.to_bytes());
    Ok(ReadOutcome::Ready(read_len))
}

fn deliver_single<M: GuestMemory + ?Sized>(
    transport: &mut MmioTransport<NetDevice>,
    mem: &M,
    total: usize,
    report: &mut ServiceReport,
) -> Result<bool, ServiceError> {
    let Some((ring, device)) = transport.queue_and_device_mut(NET_RX_QUEUE) else {
        return Err(ServiceError::Transport(
            TransportViolation::NotifyOutOfRange {
                index: u64::from(NET_RX_QUEUE),
            },
        ));
    };
    let limits = device.rx_limits();
    let chain = match ring.pop_descriptor_chain(mem, limits) {
        Ok(Some(chain)) => chain,
        Ok(None) => {
            report.rx_starved = true;
            return Ok(false);
        }
        Err(QueueViolation::Chain { .. }) => {
            device.count_rx_dropped();
            report.rejected = report.rejected.saturating_add(1);
            return Ok(true);
        }
        Err(violation) => {
            transport.set_needs_reset();
            return Err(ServiceError::Queue(violation));
        }
    };
    let fits = chain.readable_len() == 0
        && chain.writable_len() >= u64::try_from(total).unwrap_or(u64::MAX);
    let used = if fits {
        let scratch = device.rx_scratch_mut();
        scratch[10..12].copy_from_slice(&0_u16.to_le_bytes());
        match write_writable(mem, &chain, 0, &scratch[..total]) {
            Ok(written) if written == total => {
                device.count_rx_ok();
                u32::try_from(total).unwrap_or(u32::MAX)
            }
            _ => {
                transport.set_needs_reset();
                return Err(ServiceError::Fault(DeviceFault::Protocol));
            }
        }
    } else {
        device.count_rx_dropped();
        0
    };
    if let Err(violation) = transport.complete_used_deferred(NET_RX_QUEUE, mem, &chain, used) {
        transport.set_needs_reset();
        return Err(ServiceError::Transport(violation));
    }
    report.completed = report.completed.saturating_add(1);
    Ok(true)
}
