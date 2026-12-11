//! Canonical `SOMACKP` v2 64 KiB sparse-block copying and SHA-256 hashing.

use std::{fs::File, os::unix::fs::FileExt as _};

use super::{
    super::error::{Artifact, SnapshotError},
    extents::{COPY_CHUNK, Extent, next_extent},
};
use crate::snapshot::{Digest, SPARSE_BLOCK_BYTES, SparseBlockHasher, sparse_digest::is_all_zero};

const SPARSE_BLOCK_U64: u64 = SPARSE_BLOCK_BYTES as u64;

/// Writes non-zero 64 KiB aligned blocks from `bytes` (starting at block-aligned `base_offset`)
/// into `dest`, coalescing contiguous non-zero runs, and updates `hasher` with each non-zero block.
fn flush_sparse_blocks(
    artifact: Artifact,
    dest: &File,
    base_offset: u64,
    bytes: &[u8],
    hasher: &mut SparseBlockHasher,
    last_written_end: &mut u64,
) -> Result<(), SnapshotError> {
    let mut run_start: Option<usize> = None;
    let mut sub = 0_usize;
    while sub < bytes.len() {
        let block_end = (sub + SPARSE_BLOCK_BYTES).min(bytes.len());
        let block = &bytes[sub..block_end];
        if is_all_zero(block) {
            if let Some(start) = run_start.take() {
                let write_off = base_offset + u64::try_from(start).unwrap_or(u64::MAX);
                dest.write_all_at(&bytes[start..sub], write_off)
                    .map_err(|error| {
                        SnapshotError::io(artifact, "write checkpoint staging file", &error)
                    })?;
                *last_written_end = base_offset + u64::try_from(sub).unwrap_or(u64::MAX);
            }
        } else {
            let block_offset = base_offset + u64::try_from(sub).unwrap_or(u64::MAX);
            hasher.update_nonzero_block(block_offset, block);
            run_start.get_or_insert(sub);
        }
        sub = block_end;
    }
    if let Some(start) = run_start {
        let write_off = base_offset + u64::try_from(start).unwrap_or(u64::MAX);
        dest.write_all_at(&bytes[start..], write_off)
            .map_err(|error| {
                SnapshotError::io(artifact, "write checkpoint staging file", &error)
            })?;
        *last_written_end = base_offset + u64::try_from(bytes.len()).unwrap_or(u64::MAX);
    }
    Ok(())
}

/// Copies `source[..size]` into empty `dest` skipping kernel sparse holes and all-zero 64 KiB
/// blocks, returning the canonical `SOMACKP` v2 sparse-block SHA-256 digest.
pub(in super::super) fn copy_sparse_blocks_file(
    artifact: Artifact,
    source: &File,
    dest: &File,
    size: u64,
) -> Result<Digest, SnapshotError> {
    let mut hasher = SparseBlockHasher::new(size);
    let mut buffer = vec![0_u8; COPY_CHUNK];
    let mut offset = 0_u64;
    let mut last_written_end = 0_u64;

    while offset < size {
        let (start, end) = match next_extent(source, offset, size) {
            Extent::Data { start, end } => (start, end),
            Extent::Eof => break,
            Extent::Unsupported => (offset, size),
        };
        let mut cursor = ((start / SPARSE_BLOCK_U64) * SPARSE_BLOCK_U64).max(offset);
        let aligned_end = end
            .div_ceil(SPARSE_BLOCK_U64)
            .saturating_mul(SPARSE_BLOCK_U64)
            .min(size);
        while cursor < aligned_end {
            let span = usize::try_from(aligned_end - cursor)
                .unwrap_or(COPY_CHUNK)
                .min(COPY_CHUNK);
            let bytes = &mut buffer[..span];
            source
                .read_exact_at(bytes, cursor)
                .map_err(|_| SnapshotError::NotQuiescent("could not read the checkpoint disk"))?;
            flush_sparse_blocks(
                artifact,
                dest,
                cursor,
                bytes,
                &mut hasher,
                &mut last_written_end,
            )?;
            cursor += u64::try_from(span).unwrap_or(u64::MAX);
        }
        offset = cursor;
    }
    if size > 0 && last_written_end < size {
        dest.write_all_at(&[0], size - 1).map_err(|error| {
            SnapshotError::io(artifact, "write checkpoint staging file", &error)
        })?;
    }
    Ok(hasher.finish())
}

/// Copies an in-memory or virtual image of `size` bytes into empty `dest`, writing only non-zero
/// 64 KiB aligned blocks and returning the canonical `SOMACKP` v2 sparse-block SHA-256 digest.
pub(in super::super) fn copy_sparse_blocks_image(
    artifact: Artifact,
    dest: &File,
    size: u64,
    mut read: impl FnMut(u64, &mut [u8]) -> Result<(), SnapshotError>,
) -> Result<Digest, SnapshotError> {
    let mut hasher = SparseBlockHasher::new(size);
    let mut buffer = vec![0_u8; COPY_CHUNK];
    let mut offset = 0_u64;
    let mut last_written_end = 0_u64;

    while offset < size {
        let span = usize::try_from(size - offset)
            .unwrap_or(COPY_CHUNK)
            .min(COPY_CHUNK);
        let bytes = &mut buffer[..span];
        read(offset, bytes)?;
        flush_sparse_blocks(
            artifact,
            dest,
            offset,
            bytes,
            &mut hasher,
            &mut last_written_end,
        )?;
        offset += u64::try_from(span).unwrap_or(u64::MAX);
    }
    if size > 0 && last_written_end < size {
        dest.write_all_at(&[0], size - 1).map_err(|error| {
            SnapshotError::io(artifact, "write checkpoint staging file", &error)
        })?;
    }
    Ok(hasher.finish())
}

/// Computes the canonical `SOMACKP` v2 sparse-block SHA-256 digest of `file[..length]`, skipping
/// kernel sparse holes via `SEEK_DATA`/`SEEK_HOLE` (falling back to linear scan when unsupported).
pub(in super::super) fn hash_sparse_blocks_file(
    artifact: Artifact,
    file: &File,
    length: u64,
) -> Result<Digest, SnapshotError> {
    let mut hasher = SparseBlockHasher::new(length);
    let mut buffer = vec![0_u8; COPY_CHUNK];
    let mut offset = 0_u64;

    while offset < length {
        let (start, end) = match next_extent(file, offset, length) {
            Extent::Data { start, end } => (start, end),
            Extent::Eof => break,
            Extent::Unsupported => (offset, length),
        };
        let mut cursor = ((start / SPARSE_BLOCK_U64) * SPARSE_BLOCK_U64).max(offset);
        let aligned_end = end
            .div_ceil(SPARSE_BLOCK_U64)
            .saturating_mul(SPARSE_BLOCK_U64)
            .min(length);
        while cursor < aligned_end {
            let span = usize::try_from(aligned_end - cursor)
                .unwrap_or(COPY_CHUNK)
                .min(COPY_CHUNK);
            let bytes = &mut buffer[..span];
            file.read_exact_at(bytes, cursor)
                .map_err(|error| SnapshotError::io(artifact, "read", &error))?;
            let mut sub = 0_usize;
            while sub < span {
                let block_end = (sub + SPARSE_BLOCK_BYTES).min(span);
                let block_offset = cursor + u64::try_from(sub).unwrap_or(u64::MAX);
                hasher.update_block(block_offset, &bytes[sub..block_end]);
                sub = block_end;
            }
            cursor += u64::try_from(span).unwrap_or(u64::MAX);
        }
        offset = cursor;
    }
    Ok(hasher.finish())
}
