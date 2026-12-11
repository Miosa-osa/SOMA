//! Unlocked file I/O execution for a single validated virtio-blk request.

use std::os::unix::fs::FileExt as _;

use crate::head_reads::HeadReadsHandle;
use crate::virtio::{
    devices::{
        block::{
            BLOCK_SERIAL_LEN,
            request::{
                BlockOp, BlockRequest, REQUEST_HEADER_LEN, VIRTIO_BLK_S_IOERR, VIRTIO_BLK_S_OK,
            },
        },
        segments::{
            collect_readable_ranges, collect_writable_ranges, read_readable, write_writable,
        },
        service::DeviceFault,
    },
    guest_memory::{GuestAddress, GuestMemory},
    queue::chain::DescriptorChain,
};

use super::BlockIoTarget;

pub(super) fn execute_on_file<M: GuestMemory + ?Sized>(
    target: &BlockIoTarget,
    request: BlockRequest,
    chain: &DescriptorChain,
    mem: &M,
    scratch: &mut Vec<u8>,
    ranges: &mut Vec<(GuestAddress, usize)>,
) -> Result<(u8, u32), DeviceFault> {
    let outcome = match request.op {
        BlockOp::Read { offset, len } => {
            execute_read(target, offset, len, chain, mem, scratch, ranges)?
        }
        BlockOp::Write { offset, len } => {
            execute_write(target, offset, len, chain, mem, scratch, ranges)?
        }
        BlockOp::Flush => {
            if target.read_only {
                (VIRTIO_BLK_S_IOERR, 0)
            } else if target.no_flush || target.file.sync_data().is_ok() {
                (VIRTIO_BLK_S_OK, 0)
            } else {
                (VIRTIO_BLK_S_IOERR, 0)
            }
        }
        BlockOp::GetId { len } => {
            let size = usize::try_from(len)
                .ok()
                .filter(|size| *size <= BLOCK_SERIAL_LEN)
                .ok_or(DeviceFault::Protocol)?;
            if write_writable(mem, chain, 0, &target.serial[..size])? != size {
                return Err(DeviceFault::Protocol);
            }
            (VIRTIO_BLK_S_OK, len)
        }
    };
    Ok(outcome)
}

#[allow(
    clippy::too_many_arguments,
    reason = "borrows reusable worker scratch and range buffers across unlocked passes"
)]
fn execute_read<M: GuestMemory + ?Sized>(
    target: &BlockIoTarget,
    offset: u64,
    len: u32,
    chain: &DescriptorChain,
    mem: &M,
    scratch: &mut Vec<u8>,
    ranges: &mut Vec<(GuestAddress, usize)>,
) -> Result<(u8, u32), DeviceFault> {
    let size = usize::try_from(len).map_err(|_| DeviceFault::Protocol)?;
    if !in_range(target.capacity, offset, size) {
        return Ok((VIRTIO_BLK_S_IOERR, 0));
    }
    if collect_writable_ranges(chain, 0, size, ranges)? != size {
        return Err(DeviceFault::Protocol);
    }
    if let Some(result) = mem.read_from_file_vectored(&target.file, offset, ranges) {
        return Ok(match result {
            Ok(read) if read == size => {
                record_reads(target.reads.as_ref(), offset, size);
                (VIRTIO_BLK_S_OK, len)
            }
            _ => (VIRTIO_BLK_S_IOERR, 0),
        });
    }
    if scratch.len() < size {
        scratch.resize(size, 0);
    }
    let buf = &mut scratch[..size];
    match target.file.read_exact_at(buf, offset) {
        Ok(()) => {
            record_reads(target.reads.as_ref(), offset, size);
            if write_writable(mem, chain, 0, buf)? != size {
                return Err(DeviceFault::Protocol);
            }
            Ok((VIRTIO_BLK_S_OK, len))
        }
        Err(_) => Ok((VIRTIO_BLK_S_IOERR, 0)),
    }
}

#[allow(
    clippy::too_many_arguments,
    reason = "borrows reusable worker scratch and range buffers across unlocked passes"
)]
fn execute_write<M: GuestMemory + ?Sized>(
    target: &BlockIoTarget,
    offset: u64,
    len: u32,
    chain: &DescriptorChain,
    mem: &M,
    scratch: &mut Vec<u8>,
    ranges: &mut Vec<(GuestAddress, usize)>,
) -> Result<(u8, u32), DeviceFault> {
    if target.read_only {
        return Ok((VIRTIO_BLK_S_IOERR, 0));
    }
    let size = usize::try_from(len).map_err(|_| DeviceFault::Protocol)?;
    if !in_range(target.capacity, offset, size) {
        return Ok((VIRTIO_BLK_S_IOERR, 0));
    }
    if collect_readable_ranges(chain, REQUEST_HEADER_LEN, size, ranges)? != size {
        return Err(DeviceFault::Protocol);
    }
    if let Some(result) = mem.write_to_file_vectored(&target.file, offset, ranges) {
        return Ok(match result {
            Ok(written) if written == size => (VIRTIO_BLK_S_OK, 0),
            _ => (VIRTIO_BLK_S_IOERR, 0),
        });
    }
    if scratch.len() < size {
        scratch.resize(size, 0);
    }
    let buf = &mut scratch[..size];
    if read_readable(mem, chain, REQUEST_HEADER_LEN, buf)? != size {
        return Err(DeviceFault::Protocol);
    }
    match target.file.write_all_at(buf, offset) {
        Ok(()) => Ok((VIRTIO_BLK_S_OK, 0)),
        Err(_) => Ok((VIRTIO_BLK_S_IOERR, 0)),
    }
}

fn in_range(capacity: u64, offset: u64, len: usize) -> bool {
    u64::try_from(len)
        .ok()
        .and_then(|n| offset.checked_add(n))
        .is_some_and(|end| end <= capacity)
}

fn record_reads(reads: Option<&HeadReadsHandle>, offset: u64, len: usize) {
    if let Some(reads) = reads {
        let len_u64 = u64::try_from(len).unwrap_or(u64::MAX);
        crate::head_reads::record(reads, offset, len_u64);
    }
}
