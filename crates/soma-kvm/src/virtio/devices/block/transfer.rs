//! What a block device tells its driver about the largest request it answers.
//!
//! A device that says nothing leaves the driver on its own defaults, which is how a driver ends
//! up forming a request the parser has to reject. A device that declares the limit bounds the
//! driver instead. Which of the two a device is belongs to the machine contract rather than to
//! the role, because the contract is what a snapshot's compatibility is pinned to.

/// Feature: `size_max` in configuration space is valid.
pub const VIRTIO_BLK_F_SIZE_MAX: u64 = 1 << 1;
/// Feature: `seg_max` in configuration space is valid.
pub const VIRTIO_BLK_F_SEG_MAX: u64 = 1 << 2;
/// Largest number of data segments one request may use, as advertised through `seg_max`.
///
/// 128 segments fits inside the 256-entry block queue (`1 header + 128 data + 1 status = 130`),
/// lets Linux merge scattered 4 KiB page-cache writes into 512 KiB+ scatter-gather requests, and
/// pairs with [`TRANSFER_SIZE_MAX`] so `seg_max * size_max == MAX_REQUEST_BYTES` (4 MiB).
pub const TRANSFER_SEG_MAX: u32 = 128;
/// Largest single data segment advertised through `size_max` (32 KiB).
///
/// Paired with [`TRANSFER_SEG_MAX`] (128), the worst-case request a compliant driver can form is
/// `128 * 32 KiB = 4 MiB`, matching [`MAX_REQUEST_BYTES`](super::request::MAX_REQUEST_BYTES).
pub const TRANSFER_SIZE_MAX: u32 = 32 * 1024;

/// Whether a device tells its driver the largest request it answers.
///
/// The machine contract chooses, not the role. Machine contract version 1 has offered this
/// device since it was certified and its digest pins the allowlist, so version 1 keeps saying
/// nothing and only the version 2 shape declares.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TransferShape {
    /// Offer neither `size_max` nor `seg_max`; the driver keeps its own defaults.
    Undeclared,
    /// Offer both, carrying the parser's own limit and [`TRANSFER_SEG_MAX`].
    Declared,
}

impl TransferShape {
    /// The feature bits that make the two configuration fields readable.
    pub(super) const fn features(self) -> u64 {
        match self {
            Self::Undeclared => 0,
            Self::Declared => VIRTIO_BLK_F_SIZE_MAX | VIRTIO_BLK_F_SEG_MAX,
        }
    }
}
