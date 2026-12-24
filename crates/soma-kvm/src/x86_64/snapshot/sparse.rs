//! Kernel-verified sparse extent scanning, copying, and exact SHA-256 hashing.
//!
//! Ephemeral scratch volumes (10 GiB all-zero) and overlay heads (10 GiB sparse with ~100 MiB
//! of ext4 extents) spend almost all of their logical span in kernel holes. Iterating only
//! `SEEK_DATA`/`SEEK_HOLE` extents (already allowlisted in the steady-state seccomp filter)
//! avoids `pread64` syscalls and byte scans across gigabytes of holes while producing exact
//! SHA-256 digests of the logical byte stream.

mod blocks;
#[allow(unsafe_code)]
mod extents;
mod linear;
mod zero_digests;

#[cfg(test)]
mod tests;

pub(super) use blocks::{
    copy_sparse_blocks_file, copy_sparse_blocks_image, hash_sparse_blocks_file,
};
pub(super) use extents::occupied_bytes;
pub(super) use linear::hash_sparse_file;
