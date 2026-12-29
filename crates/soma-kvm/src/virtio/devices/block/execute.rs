//! Execution of one validated [`BlockOp`] against the backend.

#[cfg(unix)]
use crate::virtio::devices::segments::{collect_readable_ranges, collect_writable_ranges};
use crate::virtio::devices::segments::{read_readable, write_writable};
use crate::virtio::devices::service::DeviceFault;
use crate::virtio::guest_memory::GuestMemory;
use crate::virtio::queue::chain::DescriptorChain;

use super::request::{
    BlockOp, BlockRequest, REQUEST_HEADER_LEN, RequestError, VIRTIO_BLK_S_IOERR, VIRTIO_BLK_S_OK,
};
use super::{BLOCK_SERIAL_LEN, BlockDevice};

impl BlockDevice {
    /// Runs a validated operation; returns the status and guest data bytes written.
    pub(super) fn execute<M: GuestMemory + ?Sized>(
        &mut self,
        request: BlockRequest,
        chain: &DescriptorChain,
        mem: &M,
    ) -> Result<(u8, u32), DeviceFault> {
        let outcome = match request.op {
            BlockOp::Read { offset, len } => {
                let size = usize::try_from(len).map_err(|_| DeviceFault::Protocol)?;
                #[cfg(unix)]
                if let Some(file) = self.backend.backing_file() {
                    if collect_writable_ranges(chain, 0, size, &mut self.ranges)? != size {
                        return Err(DeviceFault::Protocol);
                    }
                    if let Some(result) = mem.read_from_file_vectored(file, offset, &self.ranges) {
                        return Ok(match result {
                            Ok(read) if read == size => {
                                if let Some(reads) = self.backend.head_reads() {
                                    crate::head_reads::record(
                                        &reads,
                                        offset,
                                        u64::try_from(size).unwrap_or(u64::MAX),
                                    );
                                }
                                (VIRTIO_BLK_S_OK, len)
                            }
                            _ => (VIRTIO_BLK_S_IOERR, 0),
                        });
                    }
                }
                if self.scratch.len() < size {
                    self.scratch.resize(size, 0);
                }
                let buf = &mut self.scratch[..size];
                match self.backend.read_at(offset, buf) {
                    Ok(read) if read == size => {
                        if write_writable(mem, chain, 0, buf)? != size {
                            return Err(DeviceFault::Protocol);
                        }
                        (VIRTIO_BLK_S_OK, len)
                    }
                    _ => (VIRTIO_BLK_S_IOERR, 0),
                }
            }
            BlockOp::Write { offset, len } => {
                let size = usize::try_from(len).map_err(|_| DeviceFault::Protocol)?;
                #[cfg(unix)]
                if !self.backend.read_only()
                    && let Some(file) = self.backend.backing_file()
                {
                    if collect_readable_ranges(chain, REQUEST_HEADER_LEN, size, &mut self.ranges)?
                        != size
                    {
                        return Err(DeviceFault::Protocol);
                    }
                    if let Some(result) = mem.write_to_file_vectored(file, offset, &self.ranges) {
                        return Ok(match result {
                            Ok(written) if written == size => (VIRTIO_BLK_S_OK, 0),
                            _ => (VIRTIO_BLK_S_IOERR, 0),
                        });
                    }
                }
                if self.scratch.len() < size {
                    self.scratch.resize(size, 0);
                }
                let buf = &mut self.scratch[..size];
                if read_readable(mem, chain, REQUEST_HEADER_LEN, buf)? != size {
                    return Err(DeviceFault::Protocol);
                }
                match self.backend.write_at(offset, buf) {
                    Ok(written) if written == size => (VIRTIO_BLK_S_OK, 0),
                    _ => (VIRTIO_BLK_S_IOERR, 0),
                }
            }
            BlockOp::Flush => match self.backend.flush() {
                Ok(()) => (VIRTIO_BLK_S_OK, 0),
                Err(_) => (VIRTIO_BLK_S_IOERR, 0),
            },
            BlockOp::GetId { len } => {
                let size = usize::try_from(len)
                    .ok()
                    .filter(|size| *size <= BLOCK_SERIAL_LEN)
                    .ok_or(DeviceFault::Protocol)?;
                if write_writable(mem, chain, 0, &self.serial[..size])? != size {
                    return Err(DeviceFault::Protocol);
                }
                (VIRTIO_BLK_S_OK, len)
            }
        };
        Ok(outcome)
    }

    pub(super) fn count(&mut self, status: u8, request: Result<BlockOp, RequestError>) {
        let slot = match (status, request) {
            (_, Err(RequestError::UnsupportedType { .. })) => &mut self.counters.unsupported,
            (_, Err(_)) => &mut self.counters.malformed,
            (VIRTIO_BLK_S_OK, Ok(_)) => &mut self.counters.ok,
            (_, Ok(op)) => {
                // A placeholder holds nothing a guest could lose.
                if matches!(op, BlockOp::Write { .. } | BlockOp::Flush) && !self.placeholder {
                    self.counters.lost_writes = self.counters.lost_writes.saturating_add(1);
                }
                &mut self.counters.io_error
            }
        };
        *slot = slot.saturating_add(1);
    }
}
