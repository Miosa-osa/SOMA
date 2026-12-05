//! Single-pass sparse checkpoint disk copy with dual v1/v2 SHA-256 verification.
//!
//! Legacy `SOMACKP` v1 checkpoints record a plain linear SHA-256 over `volume.raw`, while
//! `SOMACKP` v2 checkpoints record the canonical 64 KiB sparse-block SHA-256 produced by
//! `soma_kvm::snapshot::SparseBlockHasher`. Computing both digests during the single
//! streaming copy avoids an extra pass over disk and accepts either format while still
//! failing closed on any tampered, resized, or non-private artifact.

use std::{
    fs::{self, File, OpenOptions},
    io::{Read as _, Seek as _, SeekFrom, Write as _},
    os::unix::fs::{MetadataExt as _, OpenOptionsExt as _},
    path::Path,
};

use sha2::{Digest as _, Sha256};

use super::{BAD_SNAPSHOT, IO_FAILURE};
use crate::VolumeError;

/// Alignment and chunk size for `SOMACKP` v2 sparse-block SHA-256 digests (64 KiB).
const SPARSE_BLOCK_BYTES: usize = 64 * 1024;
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

pub(super) fn clone_sparse(
    source: File,
    target: &Path,
    length: u64,
    expected: &[u8; 32],
) -> Result<(), VolumeError> {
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
    match copy_and_verify(source, file, length, expected) {
        Ok(()) => Ok(()),
        Err(error) => {
            let _ignored = fs::remove_file(target);
            Err(error)
        }
    }
}

fn copy_and_verify(
    mut source: File,
    mut file: File,
    length: u64,
    expected: &[u8; 32],
) -> Result<(), VolumeError> {
    let mut linear = Sha256::new();
    let mut sparse = Sha256::new();
    sparse.update(SPARSE_DOMAIN_PREFIX);
    sparse.update(length.to_le_bytes());

    let mut buffer = vec![0_u8; COPY_BUFFER_BYTES];
    let mut offset = 0_u64;
    let mut skipped = false;
    while offset < length {
        let remaining = length - offset;
        let n = usize::try_from(remaining.min(buffer.len() as u64)).map_err(|_| IO_FAILURE)?;
        let bytes = &mut buffer[..n];
        source.read_exact(bytes).map_err(|_| IO_FAILURE)?;

        let mut block_offset = offset;
        for chunk in bytes.chunks(SPARSE_BLOCK_BYTES) {
            linear.update(chunk);
            if is_all_zero(chunk) {
                skipped = true;
            } else {
                let span = u32::try_from(chunk.len()).map_err(|_| IO_FAILURE)?;
                sparse.update(block_offset.to_le_bytes());
                sparse.update(span.to_le_bytes());
                sparse.update(chunk);
                if skipped {
                    file.seek(SeekFrom::Start(block_offset))
                        .map_err(|_| IO_FAILURE)?;
                    skipped = false;
                }
                file.write_all(chunk).map_err(|_| IO_FAILURE)?;
            }
            block_offset = block_offset
                .checked_add(u64::try_from(chunk.len()).map_err(|_| IO_FAILURE)?)
                .ok_or(IO_FAILURE)?;
        }
        offset = block_offset;
    }

    if source.read(&mut buffer[..1]).map_err(|_| IO_FAILURE)? != 0 {
        return Err(BAD_SNAPSHOT);
    }

    let linear_digest: [u8; 32] = linear.finalize().into();
    let sparse_digest: [u8; 32] = sparse.finalize().into();
    if &sparse_digest != expected && &linear_digest != expected {
        return Err(BAD_SNAPSHOT);
    }
    file.set_len(length)
        .and_then(|()| file.sync_all())
        .map_err(|_| IO_FAILURE)
}
