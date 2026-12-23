//! Multi-buffer receive delivery for `VIRTIO_NET_F_MRG_RXBUF`.
//!
//! When a large GSO/TSO segment arrives from the backend, the device gathers as many receive
//! descriptor chains as needed to cover `total` bytes, patches `num_buffers` in the first
//! chain's 12-byte `virtio_net_hdr_v1`, writes the bytes sequentially across the chains, and
//! publishes all chains together. If the ring runs out of buffers before `total` is covered,
//! `next_avail` is rewound so no guest buffers are leaked or partially completed, and the device
//! keeps the frame until the driver posts more. A frame that the merge limit can never place is
//! dropped instead, so it cannot block the frames behind it.

use super::super::{NET_RX_QUEUE, NetDevice};
use crate::virtio::devices::segments::write_writable;
use crate::virtio::devices::service::{DeviceFault, ServiceError, ServiceReport};
use crate::virtio::guest_memory::GuestMemory;
use crate::virtio::queue::chain::DescriptorChain;
use crate::virtio::queue::violation::QueueViolation;
use crate::virtio::transport::MmioTransport;
use crate::virtio::transport::violation::TransportViolation;

/// Upper bound on guest chains merged for a single GSO packet.
const MAX_MRG_BUFFERS: usize = 64;

enum MergeCollect {
    Ready(Vec<DescriptorChain>),
    Starved,
    /// [`MAX_MRG_BUFFERS`] chains were too small for the frame; waiting would not help.
    Unplaceable,
    BadChain {
        chains: Vec<DescriptorChain>,
        rejected: bool,
    },
}

pub(super) fn deliver_mergeable<M: GuestMemory + ?Sized>(
    transport: &mut MmioTransport<NetDevice>,
    mem: &M,
    total: usize,
    report: &mut ServiceReport,
) -> Result<bool, ServiceError> {
    let needed = u64::try_from(total).unwrap_or(u64::MAX);
    let collected = collect_merge_chains(transport, mem, needed)?;
    let chains = match collected {
        MergeCollect::Ready(chains) => chains,
        MergeCollect::Starved => {
            transport.device_mut().hold_rx(total);
            report.rx_starved = true;
            return Ok(false);
        }
        MergeCollect::Unplaceable => {
            transport.device_mut().count_rx_dropped();
            return Ok(true);
        }
        MergeCollect::BadChain { chains, rejected } => {
            transport.device_mut().count_rx_dropped();
            if rejected {
                report.rejected = report.rejected.saturating_add(1);
            }
            for chain in &chains {
                if let Err(violation) =
                    transport.complete_used_deferred(NET_RX_QUEUE, mem, chain, 0)
                {
                    transport.set_needs_reset();
                    return Err(ServiceError::Transport(violation));
                }
                report.completed = report.completed.saturating_add(1);
            }
            return Ok(true);
        }
    };
    let Ok(num_buffers) = u16::try_from(chains.len()) else {
        transport.device_mut().count_rx_dropped();
        return Ok(true);
    };
    let scratch = transport.device_mut().rx_scratch_mut();
    scratch[10..12].copy_from_slice(&num_buffers.to_le_bytes());
    let mut written_per_chain = Vec::with_capacity(chains.len());
    let mut offset = 0usize;
    for chain in &chains {
        let remaining = total - offset;
        let cap = usize::try_from(chain.writable_len()).unwrap_or(usize::MAX);
        let take = remaining.min(cap);
        let ok = write_writable(mem, chain, 0, &scratch[offset..offset + take])
            .is_ok_and(|written| written == take);
        if !ok {
            transport.set_needs_reset();
            return Err(ServiceError::Fault(DeviceFault::Protocol));
        }
        offset += take;
        written_per_chain.push(u32::try_from(take).unwrap_or(u32::MAX));
    }
    transport.device_mut().count_rx_ok();
    for (chain, used) in chains.iter().zip(written_per_chain) {
        if let Err(violation) = transport.complete_used_deferred(NET_RX_QUEUE, mem, chain, used) {
            transport.set_needs_reset();
            return Err(ServiceError::Transport(violation));
        }
        report.completed = report.completed.saturating_add(1);
    }
    Ok(true)
}

fn collect_merge_chains<M: GuestMemory + ?Sized>(
    transport: &mut MmioTransport<NetDevice>,
    mem: &M,
    needed: u64,
) -> Result<MergeCollect, ServiceError> {
    let Some((ring, device)) = transport.queue_and_device_mut(NET_RX_QUEUE) else {
        return Err(ServiceError::Transport(
            TransportViolation::NotifyOutOfRange {
                index: u64::from(NET_RX_QUEUE),
            },
        ));
    };
    let limits = device.rx_limits();
    let saved_avail = ring.avail_cursor();
    let mut chains = Vec::new();
    let mut capacity = 0u64;
    while capacity < needed {
        if chains.len() >= MAX_MRG_BUFFERS {
            ring.rewind_avail(saved_avail);
            return Ok(MergeCollect::Unplaceable);
        }
        match ring.pop_descriptor_chain(mem, limits) {
            Ok(Some(chain)) => {
                if chain.readable_len() != 0 || chain.writable_len() == 0 {
                    chains.push(chain);
                    return Ok(MergeCollect::BadChain {
                        chains,
                        rejected: false,
                    });
                }
                capacity = capacity.saturating_add(chain.writable_len());
                chains.push(chain);
            }
            Ok(None) => {
                ring.rewind_avail(saved_avail);
                return Ok(MergeCollect::Starved);
            }
            Err(QueueViolation::Chain { .. }) => {
                return Ok(MergeCollect::BadChain {
                    chains,
                    rejected: true,
                });
            }
            Err(violation) => {
                transport.set_needs_reset();
                return Err(ServiceError::Queue(violation));
            }
        }
    }
    Ok(MergeCollect::Ready(chains))
}
