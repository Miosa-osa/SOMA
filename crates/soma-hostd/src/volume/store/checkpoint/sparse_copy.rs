//! Single-pass `SEEK_DATA`/`SEEK_HOLE` sparse checkpoint disk copy with `SOMACKP` v2 fast path
//! and legacy v1 linear SHA-256 fallback.
//!
//! `SOMACKP` v2 checkpoints record the canonical 64 KiB sparse-block SHA-256 produced by
//! `soma_kvm::snapshot::SparseBlockHasher`. Skipping kernel-verified sparse holes via
//! `SEEK_DATA`/`SEEK_HOLE` avoids reading and hashing tens of gigabytes of zero holes on
//! restore/fork while still failing closed on any tampered, resized, or non-private artifact.
//! Legacy `SOMACKP` v1 linear SHA-256 digests remain accepted via an on-demand fallback pass
//! only when the fast v2 sparse-block digest does not match `expected`.

use std::{fs::File, os::unix::fs::FileExt as _};

use sha2::{Digest as _, Sha256};

use super::{BAD_SNAPSHOT, IO_FAILURE};
use crate::VolumeError;

/// Alignment and chunk size for `SOMACKP` v2 sparse-block SHA-256 digests (64 KiB).
const SPARSE_BLOCK_BYTES: usize = 64 * 1024;
const SPARSE_BLOCK_U64: u64 = SPARSE_BLOCK_BYTES as u64;
/// Domain-separation prefix for `SOMACKP` v2 sparse-block SHA-256 digests.
/// Must match `soma_kvm::snapshot::sparse_digest::DOMAIN_PREFIX` byte for byte.
const SPARSE_DOMAIN_PREFIX: &[u8] = b"soma.sparse.sha256.v1\0";
/// Streaming copy buffer size (1 MiB, an exact multiple of `SPARSE_BLOCK_BYTES`).
const COPY_BUFFER_BYTES: usize = 1 << 20;

const _: () = assert!(COPY_BUFFER_BYTES.is_multiple_of(SPARSE_BLOCK_BYTES));

fn is_all_zero(bytes: &[u8]) -> bool {
    let (chunks, remainder) = bytes.as_chunks::<8>();
    chunks.iter().all(|&word| u64::from_ne_bytes(word) == 0)
        && remainder.iter().all(|&byte| byte == 0)
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
enum ExtentProbe {
    Data { start: u64, end: u64 },
    Eof,
    Unsupported,
}

#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
fn next_data_extent(file: &File, from: u64, length: u64) -> Result<ExtentProbe, VolumeError> {
    use std::os::fd::AsRawFd as _;

    if from >= length {
        return Ok(ExtentProbe::Eof);
    }
    let off = i64::try_from(from).map_err(|_| IO_FAILURE)?;
    // SAFETY: `file` is a valid open regular-file descriptor owned by this function.
    let data = unsafe { libc::lseek(file.as_raw_fd(), off, libc::SEEK_DATA) };
    if data < 0 {
        let errno = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
        return match errno {
            libc::ENXIO => Ok(ExtentProbe::Eof),
            libc::EINVAL | libc::EOPNOTSUPP => Ok(ExtentProbe::Unsupported),
            _ => Err(IO_FAILURE),
        };
    }
    let start = u64::try_from(data).map_err(|_| IO_FAILURE)?;
    if start >= length {
        return Ok(ExtentProbe::Eof);
    }
    // SAFETY: `file` is valid and `data` is a non-negative offset within the file.
    let hole = unsafe { libc::lseek(file.as_raw_fd(), data, libc::SEEK_HOLE) };
    if hole < 0 {
        let errno = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
        return match errno {
            libc::EINVAL | libc::EOPNOTSUPP => Ok(ExtentProbe::Unsupported),
            _ => Err(IO_FAILURE),
        };
    }
    let end = u64::try_from(hole).map_err(|_| IO_FAILURE)?.min(length);
    if end <= start {
        return Ok(ExtentProbe::Unsupported);
    }
    Ok(ExtentProbe::Data { start, end })
}

#[cfg(not(target_os = "linux"))]
#[allow(clippy::unnecessary_wraps)]
fn next_data_extent(_file: &File, from: u64, length: u64) -> Result<ExtentProbe, VolumeError> {
    if from >= length {
        Ok(ExtentProbe::Eof)
    } else {
        Ok(ExtentProbe::Unsupported)
    }
}

/// The next whole blocks a copy reads from `from` on, or `None` when only a hole is left.
fn next_blocks(file: &File, from: u64, length: u64) -> Result<Option<(u64, u64)>, VolumeError> {
    Ok(match next_data_extent(file, from, length)? {
        ExtentProbe::Eof => None,
        ExtentProbe::Unsupported => Some((from, length)),
        ExtentProbe::Data { start, end } => {
            let aligned_start = (start / SPARSE_BLOCK_U64) * SPARSE_BLOCK_U64;
            let aligned_end = end
                .div_ceil(SPARSE_BLOCK_U64)
                .saturating_mul(SPARSE_BLOCK_U64)
                .min(length);
            Some((aligned_start, aligned_end))
        }
    })
}

/// The most bytes [`clone_sparse`] writes for `source`: every block that holds some data.
#[cfg(target_os = "linux")]
pub(super) fn copied_bytes(source: &File, length: u64) -> Result<u64, VolumeError> {
    let (mut bytes, mut offset) = (0, 0);
    while let Some((start, end)) = next_blocks(source, offset, length)? {
        bytes += end - start;
        offset = end;
    }
    Ok(bytes)
}

#[cfg(test)]
pub(super) fn clone_sparse(
    source: File,
    target: &std::path::Path,
    length: u64,
    expected: &[u8; 32],
) -> Result<(), VolumeError> {
    use std::{
        fs::{self, OpenOptions},
        os::unix::fs::{MetadataExt as _, OpenOptionsExt as _},
    };
    let meta = source.metadata().map_err(|_| IO_FAILURE)?;
    if !meta.is_file() || meta.len() != length || meta.mode() & 0o077 != 0 {
        return Err(BAD_SNAPSHOT);
    }
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(target)
        .map_err(|_| IO_FAILURE)?;
    let result = copy_and_verify(&source, &file, length, expected);
    drop(source);
    match result {
        Ok(()) => Ok(()),
        Err(error) => {
            let _ignored = fs::remove_file(target);
            Err(error)
        }
    }
}

pub(super) fn copy_and_verify(
    source: &File,
    target: &File,
    length: u64,
    expected: &[u8; 32],
) -> Result<(), VolumeError> {
    let mut sparse = Sha256::new();
    sparse.update(SPARSE_DOMAIN_PREFIX);
    sparse.update(length.to_le_bytes());

    let mut buffer = vec![0_u8; COPY_BUFFER_BYTES];
    let mut offset = 0_u64;
    while offset < length {
        let Some((range_start, range_end)) = next_blocks(source, offset, length)? else {
            break;
        };
        let mut cursor = range_start;
        while cursor < range_end {
            let span = usize::try_from(range_end - cursor)
                .unwrap_or(COPY_BUFFER_BYTES)
                .min(COPY_BUFFER_BYTES);
            let bytes = &mut buffer[..span];
            source
                .read_exact_at(bytes, cursor)
                .map_err(|_| IO_FAILURE)?;
            let mut block_offset = cursor;
            for chunk in bytes.chunks(SPARSE_BLOCK_BYTES) {
                if !is_all_zero(chunk) {
                    let chunk_len = u32::try_from(chunk.len()).map_err(|_| IO_FAILURE)?;
                    sparse.update(block_offset.to_le_bytes());
                    sparse.update(chunk_len.to_le_bytes());
                    sparse.update(chunk);
                    target
                        .write_all_at(chunk, block_offset)
                        .map_err(|_| IO_FAILURE)?;
                }
                block_offset = block_offset
                    .checked_add(u64::try_from(chunk.len()).map_err(|_| IO_FAILURE)?)
                    .ok_or(IO_FAILURE)?;
            }
            cursor = block_offset;
        }
        offset = cursor;
    }

    let mut trailing = [0_u8; 1];
    if source
        .read_at(&mut trailing, length)
        .map_err(|_| IO_FAILURE)?
        != 0
    {
        return Err(BAD_SNAPSHOT);
    }

    let sparse_digest: [u8; 32] = sparse.finalize().into();
    if &sparse_digest != expected {
        let linear_digest = hash_linear(source, length, &mut buffer)?;
        if &linear_digest != expected {
            return Err(BAD_SNAPSHOT);
        }
    }
    target
        .set_len(length)
        .and_then(|()| target.sync_all())
        .map_err(|_| IO_FAILURE)
}

fn hash_linear(source: &File, length: u64, buffer: &mut [u8]) -> Result<[u8; 32], VolumeError> {
    static ZEROS: [u8; SPARSE_BLOCK_BYTES] = [0_u8; SPARSE_BLOCK_BYTES];
    let zeros = &ZEROS;
    let mut linear = Sha256::new();
    let mut offset = 0_u64;
    while offset < length {
        let (data_start, data_end) = match next_data_extent(source, offset, length)? {
            ExtentProbe::Eof => {
                feed_zeros(&mut linear, length - offset, zeros);
                break;
            }
            ExtentProbe::Unsupported => (offset, length),
            ExtentProbe::Data { start, end } => (start, end),
        };
        if data_start > offset {
            feed_zeros(&mut linear, data_start - offset, zeros);
        }
        let mut cursor = data_start;
        while cursor < data_end {
            let span = usize::try_from(data_end - cursor)
                .unwrap_or(buffer.len())
                .min(buffer.len());
            let bytes = &mut buffer[..span];
            source
                .read_exact_at(bytes, cursor)
                .map_err(|_| IO_FAILURE)?;
            linear.update(&*bytes);
            cursor = cursor
                .checked_add(u64::try_from(span).map_err(|_| IO_FAILURE)?)
                .ok_or(IO_FAILURE)?;
        }
        offset = cursor;
    }
    let mut trailing = [0_u8; 1];
    if source
        .read_at(&mut trailing, length)
        .map_err(|_| IO_FAILURE)?
        != 0
    {
        return Err(BAD_SNAPSHOT);
    }
    Ok(linear.finalize().into())
}

fn feed_zeros(hasher: &mut Sha256, mut count: u64, zeros: &[u8]) {
    while count > 0 {
        let step = usize::try_from(count)
            .unwrap_or(zeros.len())
            .min(zeros.len());
        hasher.update(&zeros[..step]);
        count -= u64::try_from(step).unwrap_or(count);
    }
}
