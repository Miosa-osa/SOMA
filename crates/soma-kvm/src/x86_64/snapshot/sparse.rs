//! Kernel-verified sparse extent scanning, copying, and exact SHA-256 hashing.
//!
//! Ephemeral scratch volumes (10 GiB all-zero) and overlay heads (10 GiB sparse with ~100 MiB
//! of ext4 extents) spend almost all of their logical span in kernel holes. Iterating only
//! `SEEK_DATA`/`SEEK_HOLE` extents (already allowlisted in the steady-state seccomp filter)
//! avoids `pread64` syscalls and byte scans across gigabytes of holes while producing the
//! exact bit-for-bit SHA-256 digest of the logical byte stream.

use std::{
    fs::File,
    io,
    os::unix::fs::FileExt as _,
    os::unix::io::AsRawFd as _,
};

use super::error::{Artifact, SnapshotError};
use crate::snapshot::{
    Digest, Hasher, SPARSE_BLOCK_BYTES, SparseBlockHasher, sparse_digest::is_all_zero,
};

/// Maximum allocated data bytes scanned by [`file_is_all_zero`] before falling back.
const MAX_INSPECTED_BYTES: u64 = 1 << 20;
const INSPECT_CHUNK: usize = 16 * 1024;
const COPY_CHUNK: usize = 1 << 20;

/// Static L1/L2-hot zero block used to feed sparse holes straight into SHA-256 without disk I/O.
static ZERO_BLOCK: [u8; 64 * 1024] = [0_u8; 64 * 1024];

/// Exact SHA-256 digests of `N * 1 GiB` all-zero byte streams.
const ZERO_GIB_DIGESTS: &[(u64, [u8; 32])] = &[
    (
        1 << 30,
        [
            0x49, 0xbc, 0x20, 0xdf, 0x15, 0xe4, 0x12, 0xa6, 0x44, 0x72, 0x42, 0x1e, 0x13, 0xfe,
            0x86, 0xff, 0x1c, 0x51, 0x65, 0xe1, 0x8b, 0x2a, 0xfc, 0xcf, 0x16, 0x0d, 0x4d, 0xc1,
            0x9f, 0xe6, 0x8a, 0x14,
        ],
    ),
    (
        2 << 30,
        [
            0xa7, 0xc7, 0x44, 0xc1, 0x3c, 0xc1, 0x01, 0xed, 0x66, 0xc2, 0x9f, 0x67, 0x2f, 0x92,
            0x45, 0x55, 0x47, 0x88, 0x9c, 0xc5, 0x86, 0xce, 0x6d, 0x44, 0xfe, 0x76, 0xae, 0x82,
            0x49, 0x58, 0xea, 0x51,
        ],
    ),
    (
        4 << 30,
        [
            0x84, 0x79, 0xe4, 0x39, 0x11, 0xdc, 0x45, 0xe8, 0x9f, 0x93, 0x4f, 0xe4, 0x8d, 0x01,
            0x29, 0x7e, 0x16, 0xf5, 0x1d, 0x17, 0xaa, 0x56, 0x1d, 0x4d, 0x1c, 0x21, 0x6b, 0x1a,
            0xe0, 0xfc, 0xdd, 0xca,
        ],
    ),
    (
        5 << 30,
        [
            0x7f, 0x06, 0xc6, 0x23, 0x52, 0xae, 0xbd, 0x81, 0x25, 0xb2, 0xa1, 0x84, 0x1e, 0x2b,
            0x9e, 0x1f, 0xfc, 0xbe, 0xd6, 0x02, 0xf3, 0x81, 0xc3, 0xdc, 0xb3, 0x20, 0x02, 0x00,
            0xe3, 0x83, 0xd1, 0xd5,
        ],
    ),
    (
        8 << 30,
        [
            0xeb, 0xfb, 0x4e, 0xf1, 0x9a, 0xe4, 0x10, 0xf1, 0x90, 0x32, 0x7b, 0x5e, 0xbd, 0x31,
            0x27, 0x11, 0x26, 0x3b, 0xc7, 0x57, 0x99, 0x70, 0xe8, 0x7d, 0x9c, 0x1e, 0x2d, 0x84,
            0xe0, 0x6b, 0x3c, 0x25,
        ],
    ),
    (
        10 << 30,
        [
            0x73, 0x23, 0x77, 0xe7, 0xf4, 0xa2, 0xab, 0xdc, 0x13, 0xdd, 0xfa, 0x1e, 0xb4, 0xc9,
            0xc4, 0x97, 0xfd, 0x2a, 0x2b, 0x29, 0x46, 0x74, 0xd0, 0x56, 0xcf, 0x51, 0x58, 0x1b,
            0x47, 0xdd, 0x58, 0x6d,
        ],
    ),
    (
        16 << 30,
        [
            0x07, 0xd2, 0x17, 0xeb, 0xcc, 0xc5, 0x54, 0x80, 0xb7, 0xaf, 0xa1, 0x91, 0x67, 0x4e,
            0xc5, 0xda, 0x87, 0xf2, 0xd1, 0x4e, 0xfb, 0xc0, 0x4d, 0xbc, 0x7e, 0x40, 0xef, 0xe3,
            0x45, 0xf1, 0x67, 0x76,
        ],
    ),
    (
        20 << 30,
        [
            0x6c, 0xb1, 0x18, 0xa8, 0xf8, 0xb3, 0xc1, 0x93, 0x85, 0x87, 0x42, 0x97, 0xe2, 0x91,
            0xdc, 0xbc, 0xdf, 0x3a, 0x98, 0x37, 0xba, 0x1c, 0xa7, 0xb0, 0x0a, 0xce, 0x24, 0x91,
            0xad, 0xbf, 0xf5, 0x51,
        ],
    ),
    (
        32 << 30,
        [
            0x97, 0xaf, 0x75, 0x9f, 0xc4, 0x59, 0x7b, 0xc4, 0x17, 0x06, 0xdf, 0x77, 0xcb, 0xab,
            0x31, 0x8a, 0x57, 0xd9, 0x35, 0xba, 0xcb, 0x26, 0x2b, 0xd4, 0x09, 0xe3, 0xab, 0x76,
            0x7e, 0x07, 0x06, 0x6f,
        ],
    ),
    (
        50 << 30,
        [
            0xab, 0x74, 0x3e, 0x14, 0x5f, 0x64, 0x3a, 0x1f, 0x62, 0x37, 0xb7, 0x39, 0x0b, 0xaf,
            0x2e, 0x6e, 0xdc, 0x71, 0xd8, 0x39, 0x97, 0xf5, 0xbf, 0x4e, 0xd4, 0x0d, 0x97, 0x5f,
            0xb5, 0x0b, 0xa4, 0x23,
        ],
    ),
    (
        64 << 30,
        [
            0x57, 0xb2, 0x95, 0xba, 0x06, 0x75, 0x7c, 0x81, 0xed, 0xca, 0x2d, 0x1e, 0x29, 0x91,
            0x33, 0xb2, 0xf0, 0x59, 0xbe, 0xa2, 0x8e, 0x6c, 0xf9, 0xf4, 0x38, 0xd7, 0x74, 0x16,
            0x11, 0xc3, 0x65, 0x41,
        ],
    ),
    (
        100 << 30,
        [
            0xf0, 0xb1, 0x4a, 0x8d, 0xa7, 0xf1, 0xc4, 0x8a, 0x08, 0x46, 0x64, 0x7a, 0x07, 0x8b,
            0x97, 0x95, 0x6e, 0xdd, 0x8d, 0xf4, 0x51, 0xa6, 0x2f, 0xc4, 0xb4, 0x66, 0x87, 0x9a,
            0xa2, 0x4d, 0x4f, 0xd7,
        ],
    ),
];

enum Extent {
    Data { start: u64, end: u64 },
    Eof,
    Unsupported,
}

fn next_extent(file: &File, offset: u64, length: u64) -> Extent {
    let Ok(seek_offset) = libc::off_t::try_from(offset) else {
        return Extent::Unsupported;
    };
    let fd = file.as_raw_fd();
    // SAFETY: `fd` is borrowed from a live `File`, and `SEEK_DATA` only queries file extents.
    let data = unsafe { libc::lseek(fd, seek_offset, libc::SEEK_DATA) };
    if data < 0 {
        return if io::Error::last_os_error().raw_os_error() == Some(libc::ENXIO) {
            Extent::Eof
        } else {
            Extent::Unsupported
        };
    }
    let Ok(start) = u64::try_from(data) else {
        return Extent::Unsupported;
    };
    if start >= length {
        return Extent::Eof;
    }
    // SAFETY: `fd` is live and `data` is a valid non-negative byte offset returned above.
    let hole = unsafe { libc::lseek(fd, data, libc::SEEK_HOLE) };
    if hole < 0 {
        return Extent::Unsupported;
    }
    let Ok(hole_offset) = u64::try_from(hole) else {
        return Extent::Unsupported;
    };
    let end = hole_offset.min(length);
    if end <= start {
        return Extent::Unsupported;
    }
    Extent::Data { start, end }
}

fn hash_zeros(hasher: &mut Hasher, mut remaining: u64) {
    while remaining > 0 {
        let take = usize::try_from(remaining)
            .unwrap_or(ZERO_BLOCK.len())
            .min(ZERO_BLOCK.len());
        hasher.update(&ZERO_BLOCK[..take]);
        remaining -= u64::try_from(take).unwrap_or(u64::MAX);
    }
}

/// Returns `true` only when the kernel proves every byte of `file[..length]` is `0x00`
/// within the small allocated-extent budget.
pub(super) fn file_is_all_zero(file: &File, length: u64) -> bool {
    let mut offset = 0_u64;
    let mut inspected = 0_u64;
    let mut buffer = [0_u8; INSPECT_CHUNK];

    while offset < length {
        let (start, end) = match next_extent(file, offset, length) {
            Extent::Data { start, end } => (start, end),
            Extent::Eof => return true,
            Extent::Unsupported => return false,
        };
        inspected = inspected.saturating_add(end - start);
        if inspected > MAX_INSPECTED_BYTES {
            return false;
        }
        let mut cursor = start;
        while cursor < end {
            let chunk = usize::try_from(end - cursor)
                .unwrap_or(INSPECT_CHUNK)
                .min(INSPECT_CHUNK);
            if file.read_exact_at(&mut buffer[..chunk], cursor).is_err() {
                return false;
            }
            if buffer[..chunk].iter().any(|&byte| byte != 0) {
                return false;
            }
            cursor += u64::try_from(chunk).unwrap_or(u64::MAX);
        }
        offset = end;
    }
    true
}

/// Returns the exact SHA-256 digest of `length` zero bytes.
#[must_use]
pub(super) fn zero_digest(length: u64) -> Digest {
    for &(known_len, bytes) in ZERO_GIB_DIGESTS {
        if known_len == length {
            return Digest::from_bytes(bytes);
        }
    }
    let mut hasher = Hasher::new();
    hash_zeros(&mut hasher, length);
    hasher.finish()
}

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
        dest.write_all_at(&[0], size - 1)
            .map_err(|error| SnapshotError::io(artifact, "write checkpoint staging file", &error))?;
    }
    Ok(Some(hasher.finish()))
}

/// Computes the exact SHA-256 digest of `file[..length]`, skipping kernel sparse holes, or
/// returns `Ok(None)` if `SEEK_DATA` is unsupported.
pub(super) fn hash_sparse_file(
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
            hasher.update_block(block_offset, block);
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
pub(super) fn copy_sparse_blocks_file(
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
        dest.write_all_at(&[0], size - 1)
            .map_err(|error| SnapshotError::io(artifact, "write checkpoint staging file", &error))?;
    }
    Ok(hasher.finish())
}

/// Copies an in-memory or virtual image of `size` bytes into empty `dest`, writing only non-zero
/// 64 KiB aligned blocks and returning the canonical `SOMACKP` v2 sparse-block SHA-256 digest.
pub(super) fn copy_sparse_blocks_image(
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
        dest.write_all_at(&[0], size - 1)
            .map_err(|error| SnapshotError::io(artifact, "write checkpoint staging file", &error))?;
    }
    Ok(hasher.finish())
}

/// Computes the canonical `SOMACKP` v2 sparse-block SHA-256 digest of `file[..length]`, skipping
/// kernel sparse holes via `SEEK_DATA`/`SEEK_HOLE` (falling back to linear scan when unsupported).
pub(super) fn hash_sparse_blocks_file(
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

#[cfg(test)]
mod tests {
    use std::io::Read as _;
    use std::os::unix::fs::FileExt as _;

    use super::{
        Artifact, copy_sparse_blocks_file, copy_sparse_blocks_image, copy_sparse_file,
        file_is_all_zero, hash_sparse_blocks_file, hash_sparse_file, zero_digest,
    };
    use crate::snapshot::{Hasher, SPARSE_BLOCK_BYTES, SparseBlockHasher};

    #[test]
    fn sparse_zero_file_with_trailing_zero_byte_is_detected_and_matches_hasher() {
        let file = tempfile::tempfile().expect("tempfile");
        let length = 8 * 1024 * 1024_u64;
        file.set_len(length).expect("set_len");
        assert!(file_is_all_zero(&file, length));

        file.write_all_at(&[0], length - 1).expect("tail zero");
        assert!(file_is_all_zero(&file, length));

        let mut expected = Hasher::new();
        let zeros = vec![0_u8; 1 << 20];
        for _ in 0..8 {
            expected.update(&zeros);
        }
        assert_eq!(zero_digest(length), expected.finish());
    }

    #[test]
    fn sparse_file_with_nonzero_byte_is_rejected() {
        let file = tempfile::tempfile().expect("tempfile");
        let length = 8 * 1024 * 1024_u64;
        file.set_len(length).expect("set_len");
        file.write_all_at(&[1], 4 * 1024 * 1024).expect("write");
        assert!(!file_is_all_zero(&file, length));
    }

    #[test]
    fn copy_and_hash_sparse_file_match_full_sha256_on_mixed_holes_and_data() {
        let mut src = tempfile::tempfile().expect("src");
        let mut dst = tempfile::tempfile().expect("dst");
        let length = 12 * 1024 * 1024_u64;
        src.set_len(length).expect("set_len");
        src.write_all_at(b"alpha-extent", 2 * 1024 * 1024 + 17)
            .expect("write 1");
        src.write_all_at(b"omega-extent", 9 * 1024 * 1024 + 4093)
            .expect("write 2");

        let copied_digest = copy_sparse_file(Artifact::Overlay, &src, &dst, length)
            .expect("copy")
            .expect("SEEK_DATA supported");
        assert_eq!(dst.metadata().expect("meta").len(), length);
        let hashed_digest = hash_sparse_file(Artifact::Overlay, &dst, length)
            .expect("hash")
            .expect("SEEK_DATA supported");
        assert_eq!(copied_digest, hashed_digest);

        let mut expected_bytes = Vec::new();
        std::io::Seek::rewind(&mut src).expect("rewind src");
        src.read_to_end(&mut expected_bytes).expect("read src");
        let mut actual_bytes = Vec::new();
        std::io::Seek::rewind(&mut dst).expect("rewind dst");
        dst.read_to_end(&mut actual_bytes).expect("read dst");
        assert_eq!(actual_bytes, expected_bytes);

        let mut naive = Hasher::new();
        naive.update(&expected_bytes);
        assert_eq!(copied_digest, naive.finish());
    }

    #[test]
    fn sparse_block_copy_image_and_hash_match_streaming_hasher() {
        let mut src = tempfile::tempfile().expect("src");
        let mut dst_file = tempfile::tempfile().expect("dst file");
        let dst_img = tempfile::tempfile().expect("dst img");
        // Non-block-aligned length with two separate 4 KiB extents inside block 0,
        // a middle hole spanning several 64 KiB blocks, and a trailing partial block.
        let length = (SPARSE_BLOCK_BYTES * 5 + 13_579) as u64;
        src.set_len(length).expect("set_len");
        src.write_all_at(b"first-4k", 123).expect("w1");
        src.write_all_at(b"second-4k-same-block", 12_288).expect("w2");
        src.write_all_at(b"far-extent", (SPARSE_BLOCK_BYTES * 3 + 77) as u64)
            .expect("w3");
        src.write_all_at(b"tail!", length - 5).expect("w4");

        let d_file = copy_sparse_blocks_file(Artifact::Overlay, &src, &dst_file, length)
            .expect("copy sparse blocks file");
        let d_hash = hash_sparse_blocks_file(Artifact::Overlay, &dst_file, length)
            .expect("hash sparse blocks file");
        assert_eq!(d_file, d_hash);
        assert_eq!(dst_file.metadata().expect("meta").len(), length);

        let mut full = Vec::new();
        std::io::Seek::rewind(&mut src).expect("rewind src");
        src.read_to_end(&mut full).expect("read src");
        let d_img = copy_sparse_blocks_image(Artifact::Memory, &dst_img, length, |off, buf| {
            let start = usize::try_from(off).unwrap();
            buf.copy_from_slice(&full[start..start + buf.len()]);
            Ok(())
        })
        .expect("copy sparse blocks image");
        assert_eq!(d_img, d_file);
        assert_eq!(
            hash_sparse_blocks_file(Artifact::Memory, &dst_img, length).expect("hash img"),
            d_file
        );

        let mut actual = Vec::new();
        std::io::Seek::rewind(&mut dst_file).expect("rewind dst");
        dst_file.read_to_end(&mut actual).expect("read dst");
        assert_eq!(actual, full);

        assert_eq!(SparseBlockHasher::of(&full), d_file);
    }
}
