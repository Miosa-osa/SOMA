//! Legacy linear SHA-256 hashing and copying accelerated over kernel sparse holes.

use std::{fs::File, os::unix::fs::FileExt as _};

use super::{
    super::error::{Artifact, SnapshotError},
    extents::{COPY_CHUNK, Extent, next_extent},
    zero_digests::{file_is_all_zero, hash_zeros, zero_digest},
};
use crate::snapshot::{Digest, Hasher};

/// Copies `source[..size]` into empty `dest` skipping kernel sparse holes and returns the exact
/// SHA-256 digest of all `size` bytes, or `Ok(None)` if `source` does not support `SEEK_DATA`.
#[cfg(test)]
pub(super) fn copy_sparse_file(
    artifact: Artifact,
    source: &File,
    dest: &File,
    size: u64,
) -> Result<Option<Digest>, SnapshotError> {
    if file_is_all_zero(source, size) {
        if size > 0 {
            dest.write_all_at(&[0], size - 1).map_err(|error| {
                SnapshotError::io(artifact, "write checkpoint staging file", &error)
            })?;
        }
        return Ok(Some(zero_digest(size)));
    }
    let mut offset = 0_u64;
    let mut last_written_end = 0_u64;
    let mut hasher = Hasher::new();
    let mut buffer = vec![0_u8; COPY_CHUNK];

    while offset < size {
        let (start, end) = match next_extent(source, offset, size) {
            Extent::Data { start, end } => (start, end),
            Extent::Eof => {
                hash_zeros(&mut hasher, size - offset);
                break;
            }
            Extent::Unsupported => {
                if offset == 0 {
                    return Ok(None);
                }
                (offset, size)
            }
        };
        if start > offset {
            hash_zeros(&mut hasher, start - offset);
        }
        let mut cursor = start;
        while cursor < end {
            let span = usize::try_from(end - cursor)
                .unwrap_or(COPY_CHUNK)
                .min(COPY_CHUNK);
            let bytes = &mut buffer[..span];
            source
                .read_exact_at(bytes, cursor)
                .map_err(|_| SnapshotError::NotQuiescent("could not read the checkpoint disk"))?;
            let chunk_end = cursor + u64::try_from(span).unwrap_or(u64::MAX);
            if bytes.iter().any(|&byte| byte != 0) {
                dest.write_all_at(bytes, cursor).map_err(|error| {
                    SnapshotError::io(artifact, "write checkpoint staging file", &error)
                })?;
                last_written_end = chunk_end;
            }
            hasher.update(bytes);
            cursor = chunk_end;
        }
        offset = end;
    }
    if size > 0 && last_written_end < size {
        dest.write_all_at(&[0], size - 1).map_err(|error| {
            SnapshotError::io(artifact, "write checkpoint staging file", &error)
        })?;
    }
    Ok(Some(hasher.finish()))
}

/// Computes the exact SHA-256 digest of `file[..length]`, skipping kernel sparse holes, or
/// returns `Ok(None)` if `SEEK_DATA` is unsupported.
pub(in super::super) fn hash_sparse_file(
    artifact: Artifact,
    file: &File,
    length: u64,
) -> Result<Option<Digest>, SnapshotError> {
    if file_is_all_zero(file, length) {
        return Ok(Some(zero_digest(length)));
    }
    let mut offset = 0_u64;
    let mut hasher = Hasher::new();
    let mut buffer = vec![0_u8; COPY_CHUNK];

    while offset < length {
        let (start, end) = match next_extent(file, offset, length) {
            Extent::Data { start, end } => (start, end),
            Extent::Eof => {
                hash_zeros(&mut hasher, length - offset);
                break;
            }
            Extent::Unsupported => {
                if offset == 0 {
                    return Ok(None);
                }
                (offset, length)
            }
        };
        if start > offset {
            hash_zeros(&mut hasher, start - offset);
        }
        let mut cursor = start;
        while cursor < end {
            let span = usize::try_from(end - cursor)
                .unwrap_or(COPY_CHUNK)
                .min(COPY_CHUNK);
            let bytes = &mut buffer[..span];
            file.read_exact_at(bytes, cursor)
                .map_err(|error| SnapshotError::io(artifact, "read", &error))?;
            hasher.update(bytes);
            cursor += u64::try_from(span).unwrap_or(u64::MAX);
        }
        offset = end;
    }
    Ok(Some(hasher.finish()))
}
