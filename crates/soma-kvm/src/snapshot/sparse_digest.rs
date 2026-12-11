//! Canonical sparse-block SHA-256 hashing for resident checkpoints (`SOMACKP` v2).
//!
//! A resident sandbox holds gigabytes of sparse zero holes across guest RAM, the private
//! overlay head, and an ephemeral scratch volume. Hashing fixed 64 KiB aligned blocks and
//! skipping all-zero blocks binds every non-zero byte, its exact offset, and the exact
//! logical length into SHA-256 without spending seconds compressing gigabytes of zero holes.
//!
//! Because all-zero blocks are skipped identically whether backed by a kernel hole or
//! allocated zero bytes, the digest is independent of filesystem block size and matches
//! identically between `SEEK_DATA` file scans and raw byte streams during checkpoint transfer.

use sha2::{Digest as _, Sha256};

use super::Digest;

/// Alignment and chunk size for sparse-block checkpoint digests (64 KiB).
pub const SPARSE_BLOCK_BYTES: usize = 64 * 1024;

/// Domain-separation prefix for `SOMACKP` v2 sparse-block SHA-256 digests.
const DOMAIN_PREFIX: &[u8] = b"soma.sparse.sha256.v1\0";

/// Returns `true` when every byte in `bytes` is `0x00`.
#[must_use]
pub fn is_all_zero(bytes: &[u8]) -> bool {
    let (chunks, remainder) = bytes.as_chunks::<8>();
    chunks.iter().all(|&word| u64::from_ne_bytes(word) == 0)
        && remainder.iter().all(|&byte| byte == 0)
}

/// Incremental sparse-block SHA-256 hasher over a fixed-length logical byte stream.
///
/// Supports both block-aligned updates with explicit offsets (for `SEEK_DATA` scans)
/// and arbitrary sequential streaming updates (for checkpoint export/import streams).
#[derive(Clone)]
pub struct SparseBlockHasher {
    hasher: Sha256,
    logical_len: u64,
    stream_offset: u64,
    pending: Vec<u8>,
}

impl SparseBlockHasher {
    /// Creates a new sparse-block hasher bound to `logical_len` logical bytes.
    #[must_use]
    pub fn new(logical_len: u64) -> Self {
        let mut hasher = Sha256::new();
        hasher.update(DOMAIN_PREFIX);
        hasher.update(logical_len.to_le_bytes());
        Self {
            hasher,
            logical_len,
            stream_offset: 0,
            pending: Vec::new(),
        }
    }

    /// Feeds one aligned `64 KiB` (or final truncated) block at `offset`.
    ///
    /// All-zero blocks are skipped; non-zero blocks bind `(offset, len, bytes)` into SHA-256.
    /// Callers must pass blocks in strictly ascending block-aligned offset order.
    pub fn update_block(&mut self, offset: u64, bytes: &[u8]) {
        debug_assert!(offset.is_multiple_of(SPARSE_BLOCK_BYTES as u64));
        debug_assert!(bytes.len() <= SPARSE_BLOCK_BYTES);
        debug_assert!(offset.saturating_add(bytes.len() as u64) <= self.logical_len);
        if bytes.is_empty() || is_all_zero(bytes) {
            return;
        }
        self.update_nonzero_block(offset, bytes);
    }

    /// Feeds one aligned non-zero block already checked by [`is_all_zero`], avoiding a second
    /// scan of the block during single-pass sparse copy.
    pub fn update_nonzero_block(&mut self, offset: u64, bytes: &[u8]) {
        debug_assert!(offset.is_multiple_of(SPARSE_BLOCK_BYTES as u64));
        debug_assert!(!bytes.is_empty() && bytes.len() <= SPARSE_BLOCK_BYTES);
        debug_assert!(offset.saturating_add(bytes.len() as u64) <= self.logical_len);
        debug_assert!(!is_all_zero(bytes));
        let span = u32::try_from(bytes.len()).unwrap_or(u32::MAX);
        self.hasher.update(offset.to_le_bytes());
        self.hasher.update(span.to_le_bytes());
        self.hasher.update(bytes);
    }

    /// Feeds an arbitrary sequential slice from a raw byte stream.
    pub fn update_stream(&mut self, mut bytes: &[u8]) {
        if !self.pending.is_empty() {
            let need = SPARSE_BLOCK_BYTES - self.pending.len();
            let take = need.min(bytes.len());
            self.pending.extend_from_slice(&bytes[..take]);
            bytes = &bytes[take..];
            if self.pending.len() == SPARSE_BLOCK_BYTES {
                let block_offset = self.stream_offset;
                self.stream_offset = self.stream_offset.saturating_add(SPARSE_BLOCK_BYTES as u64);
                let block = std::mem::take(&mut self.pending);
                self.update_block(block_offset, &block);
            }
        }
        while bytes.len() >= SPARSE_BLOCK_BYTES {
            let (block, rest) = bytes.split_at(SPARSE_BLOCK_BYTES);
            let block_offset = self.stream_offset;
            self.stream_offset = self.stream_offset.saturating_add(SPARSE_BLOCK_BYTES as u64);
            self.update_block(block_offset, block);
            bytes = rest;
        }
        if !bytes.is_empty() {
            if self.pending.capacity() < SPARSE_BLOCK_BYTES {
                self.pending
                    .reserve(SPARSE_BLOCK_BYTES - self.pending.len());
            }
            self.pending.extend_from_slice(bytes);
        }
    }

    /// Finalizes the sparse-block SHA-256 digest.
    #[must_use]
    pub fn finish(mut self) -> Digest {
        if !self.pending.is_empty() {
            let block_offset = self.stream_offset;
            let block = std::mem::take(&mut self.pending);
            self.update_block(block_offset, &block);
        }
        let digest: [u8; 32] = self.hasher.finalize().into();
        Digest::from_bytes(digest)
    }

    /// Convenience helper for hashing a complete in-memory slice.
    #[must_use]
    pub fn of(bytes: &[u8]) -> Digest {
        let mut hasher = Self::new(bytes.len() as u64);
        hasher.update_stream(bytes);
        hasher.finish()
    }
}

#[cfg(test)]
mod tests {
    use super::{SPARSE_BLOCK_BYTES, SparseBlockHasher, is_all_zero};

    #[test]
    fn streaming_and_block_updates_produce_identical_digests_across_chunk_boundaries() {
        let len = (SPARSE_BLOCK_BYTES * 3 + 1234) as u64;
        let mut data = vec![0_u8; usize::try_from(len).unwrap()];
        data[4096] = 0xAB;
        data[12288] = 0xCD;
        data[SPARSE_BLOCK_BYTES * 2 + 7] = 0x42;
        let last = data.len() - 1;
        data[last] = 0xFF;

        let mut by_block = SparseBlockHasher::new(len);
        by_block.update_block(0, &data[0..SPARSE_BLOCK_BYTES]);
        // Block 1 is all zero and skipped.
        by_block.update_block(
            (SPARSE_BLOCK_BYTES * 2) as u64,
            &data[SPARSE_BLOCK_BYTES * 2..SPARSE_BLOCK_BYTES * 3],
        );
        by_block.update_block(
            (SPARSE_BLOCK_BYTES * 3) as u64,
            &data[SPARSE_BLOCK_BYTES * 3..],
        );
        let expected = by_block.finish();

        for chunk_size in [1, 777, 4096, 65536, 131_072, data.len()] {
            let mut streaming = SparseBlockHasher::new(len);
            for chunk in data.chunks(chunk_size) {
                streaming.update_stream(chunk);
            }
            assert_eq!(
                streaming.finish(),
                expected,
                "mismatch for chunk_size={chunk_size}"
            );
        }
    }

    #[test]
    fn length_and_single_bit_flips_always_change_digest() {
        let d_empty = SparseBlockHasher::new(0).finish();
        let d_zero_1m = SparseBlockHasher::new(1 << 20).finish();
        let d_zero_2m = SparseBlockHasher::new(2 << 20).finish();
        assert_ne!(d_empty, d_zero_1m);
        assert_ne!(d_zero_1m, d_zero_2m);

        let mut one_bit = vec![0_u8; SPARSE_BLOCK_BYTES + 16];
        let d_clean = SparseBlockHasher::of(&one_bit);
        one_bit[SPARSE_BLOCK_BYTES + 15] = 1;
        assert_ne!(SparseBlockHasher::of(&one_bit), d_clean);
    }

    #[test]
    fn all_zero_helper_handles_unaligned_lengths_and_nonzero_tail() {
        assert!(is_all_zero(&[]));
        assert!(is_all_zero(&[0; 13]));
        assert!(is_all_zero(&[0; 64]));
        assert!(!is_all_zero(&[0, 0, 0, 0, 0, 0, 0, 0, 1]));
    }
}
