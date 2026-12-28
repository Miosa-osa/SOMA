//! Unlocked batch execution for file-backed virtio-blk devices.
//!
//! Pops and validates a bounded batch of descriptor chains while holding `Mutex<MmioBus>`,
//! executes blocking disk I/O with the bus lock released so vCPU MMIO exits never stall on it,
//! and re-acquires the lock only to record completions. One device thread serves every device, so
//! vsock and network traffic does wait for the batch, and for a flush as long as the disk takes.

#[cfg(unix)]
mod io;
#[cfg(all(test, unix))]
mod tests;

#[cfg(unix)]
use std::{fs::File, sync::Arc};

#[cfg(unix)]
use crate::head_reads::HeadReadsHandle;
#[cfg(unix)]
use crate::virtio::{
    devices::{
        segments::write_writable,
        service::{ChainHandler, DeviceFault, ServiceError, ServiceReport},
    },
    guest_memory::{GuestAddress, GuestMemory},
    queue::{chain::DescriptorChain, violation::QueueViolation},
    transport::{MmioTransport, violation::TransportViolation},
};

#[cfg(unix)]
use super::{
    BLOCK_SERIAL_LEN, BlockDevice,
    request::{
        BlockOp, BlockRequest, RequestError, SECTOR_SIZE, VIRTIO_BLK_S_IOERR, parse_request,
    },
};

/// Cloned file-backed execution target safe to use outside `Mutex<MmioBus>`.
#[cfg(unix)]
#[derive(Clone)]
pub struct BlockIoTarget {
    pub(super) file: Arc<File>,
    pub(super) capacity: u64,
    pub(super) read_only: bool,
    pub(super) no_flush: bool,
    pub(super) reads: Option<HeadReadsHandle>,
    pub(super) serial: [u8; BLOCK_SERIAL_LEN],
    pub(super) reset_epoch: u64,
}

#[cfg(unix)]
pub(super) enum PoppedItem {
    Valid {
        chain: DescriptorChain,
        request: BlockRequest,
    },
    Rejected {
        chain: DescriptorChain,
        status: u8,
        status_skip: u64,
        error: RequestError,
    },
    NoStatus {
        chain: DescriptorChain,
    },
}

/// One popped batch of virtio-blk requests ready to execute outside `Mutex<MmioBus>`.
#[cfg(unix)]
pub struct BlockBatch {
    pub(super) target: BlockIoTarget,
    pub(super) items: Vec<PoppedItem>,
    pub(super) rejected_chains: u32,
    pub(super) exhausted: bool,
}

/// Result of executing one item in a [`BlockBatch`].
#[cfg(unix)]
pub struct BlockCompletion {
    pub(super) chain: DescriptorChain,
    pub(super) status: u8,
    pub(super) status_skip: Option<u64>,
    pub(super) used_len: u32,
    pub(super) request: Result<BlockOp, RequestError>,
}

/// Executed results ready to commit back into the virtio-blk transport under `Mutex<MmioBus>`.
#[cfg(unix)]
pub struct ExecutedBlockBatch {
    pub(super) reset_epoch: u64,
    pub(super) completions: Vec<BlockCompletion>,
    pub(super) rejected_chains: u32,
    pub(super) exhausted: bool,
}

#[cfg(unix)]
impl BlockBatch {
    /// Executes every popped request against the backing file without holding `Mutex<MmioBus>`.
    ///
    /// # Errors
    /// Returns [`DeviceFault`] if guest memory access fails.
    pub fn execute<M: GuestMemory + ?Sized>(
        self,
        mem: &M,
        scratch: &mut Vec<u8>,
        ranges: &mut Vec<(GuestAddress, usize)>,
    ) -> Result<ExecutedBlockBatch, DeviceFault> {
        let mut completions = Vec::with_capacity(self.items.len());
        for item in self.items {
            match item {
                PoppedItem::Valid { chain, request } => {
                    let (status, data_len) =
                        io::execute_on_file(&self.target, request, &chain, mem, scratch, ranges)?;
                    completions.push(BlockCompletion {
                        chain,
                        status,
                        status_skip: Some(request.status_skip),
                        used_len: data_len.saturating_add(1),
                        request: Ok(request.op),
                    });
                }
                PoppedItem::Rejected {
                    chain,
                    status,
                    status_skip,
                    error,
                } => completions.push(BlockCompletion {
                    chain,
                    status,
                    status_skip: Some(status_skip),
                    used_len: 1,
                    request: Err(error),
                }),
                PoppedItem::NoStatus { chain } => completions.push(BlockCompletion {
                    chain,
                    status: VIRTIO_BLK_S_IOERR,
                    status_skip: None,
                    used_len: 0,
                    request: Err(RequestError::NoStatus),
                }),
            }
        }
        Ok(ExecutedBlockBatch {
            reset_epoch: self.target.reset_epoch,
            completions,
            rejected_chains: self.rejected_chains,
            exhausted: self.exhausted,
        })
    }
}

/// Pops up to `budget` requests from a file-backed block transport for unlocked I/O execution.
///
/// # Errors
/// Returns transport or queue errors; the transport is already marked on fatal faults.
#[cfg(unix)]
pub fn pop_block_batch<M: GuestMemory + ?Sized>(
    transport: &mut MmioTransport<BlockDevice>,
    mem: &M,
    budget: u32,
) -> Result<Option<BlockBatch>, ServiceError> {
    if !transport.is_active() {
        return Err(ServiceError::Transport(
            TransportViolation::NotifyBeforeDriverOk,
        ));
    }
    let Some(target) = transport.device().io_target() else {
        return Ok(None);
    };
    let limits = transport.device().limits();
    let mut items = Vec::new();
    let mut rejected_chains = 0_u32;
    let mut exhausted = false;
    let mut remaining = budget;
    loop {
        if remaining == 0 {
            if let Some((ring, _)) = transport.queue_and_device_mut(0) {
                match ring.pending(mem) {
                    Ok(pending) => exhausted = pending > 0,
                    Err(violation) => {
                        transport.set_needs_reset();
                        return Err(ServiceError::Queue(violation));
                    }
                }
            }
            break;
        }
        remaining -= 1;
        let Some((ring, device)) = transport.queue_and_device_mut(0) else {
            return Err(ServiceError::Transport(
                TransportViolation::NotifyOutOfRange { index: 0 },
            ));
        };
        let chain = match ring.pop_descriptor_chain(mem, device.chain_limits(0)) {
            Ok(Some(chain)) => chain,
            Ok(None) => break,
            Err(QueueViolation::Chain { .. }) => {
                rejected_chains = rejected_chains.saturating_add(1);
                continue;
            }
            Err(violation) => {
                transport.set_needs_reset();
                return Err(ServiceError::Queue(violation));
            }
        };
        let item = match parse_request(mem, &chain, limits) {
            Ok(request) => PoppedItem::Valid { chain, request },
            Err(RequestError::NoStatus) => PoppedItem::NoStatus { chain },
            Err(error) => PoppedItem::Rejected {
                status: error.status(),
                status_skip: chain.writable_len().saturating_sub(1),
                chain,
                error,
            },
        };
        items.push(item);
    }
    Ok(Some(BlockBatch {
        target,
        items,
        rejected_chains,
        exhausted,
    }))
}

/// Commits an executed block batch back to the transport if the device was not reset mid-flight.
///
/// # Errors
/// Returns transport or device fault errors; the transport is already marked on fatal faults.
#[cfg(unix)]
pub fn complete_block_batch<M: GuestMemory + ?Sized>(
    transport: &mut MmioTransport<BlockDevice>,
    mem: &M,
    batch: Result<ExecutedBlockBatch, DeviceFault>,
) -> Result<ServiceReport, ServiceError> {
    let executed = match batch {
        Ok(executed) => executed,
        Err(fault) => {
            transport.set_needs_reset();
            return Err(ServiceError::Fault(fault));
        }
    };
    if !transport.is_active() || transport.device().reset_epoch() != executed.reset_epoch {
        return Ok(ServiceReport::default());
    }
    let mut report = ServiceReport {
        rejected: executed.rejected_chains,
        exhausted: executed.exhausted,
        ..ServiceReport::default()
    };
    for completion in executed.completions {
        let device = transport.device_mut();
        device.count(completion.status, completion.request);
        if let Some(status_skip) = completion.status_skip
            && write_writable(mem, &completion.chain, status_skip, &[completion.status]).map_err(
                |error| {
                    transport.set_needs_reset();
                    ServiceError::Fault(DeviceFault::Memory(error))
                },
            )? != 1
        {
            transport.set_needs_reset();
            return Err(ServiceError::Fault(DeviceFault::Protocol));
        }
        if let Err(violation) =
            transport.complete_used_deferred(0, mem, &completion.chain, completion.used_len)
        {
            transport.set_needs_reset();
            return Err(ServiceError::Transport(violation));
        }
        report.completed = report.completed.saturating_add(1);
    }
    if report.completed > 0 {
        match transport.finish_used_batch(0, mem) {
            Ok(notify) => report.interrupt = notify,
            Err(violation) => {
                transport.set_needs_reset();
                return Err(ServiceError::Transport(violation));
            }
        }
    }
    Ok(report)
}

#[cfg(unix)]
impl BlockDevice {
    /// Returns a cloned file-backed target for unlocked I/O passes, or `None` for non-file stores.
    #[must_use]
    pub fn io_target(&self) -> Option<BlockIoTarget> {
        let file = self.backend.backing_file_arc()?;
        Some(BlockIoTarget {
            file,
            capacity: self.capacity_sectors * SECTOR_SIZE,
            read_only: self.backend.read_only(),
            no_flush: self.backend.is_no_flush(),
            reads: self.backend.head_reads(),
            serial: self.serial,
            reset_epoch: self.reset_epoch,
        })
    }
}
