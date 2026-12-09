//! Memory-object descriptor and validation for `memory.raw`.
//!
//! The descriptor binds the SHA-256 digest and the exact page-aligned byte size of the
//! immutable memory artifact.
//! Validation helpers fail closed on any size, alignment, or digest disagreement.

#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
#[allow(unsafe_code)]
mod mapping;
#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
#[allow(unsafe_code)]
mod resident;

use std::{error::Error, fmt};

#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
pub use mapping::{MappingError, MappingOperation, PrivateMapping};
#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
pub use resident::ResidentMapping;

use super::{
    Digest, WireError,
    wire::{Reader, Writer},
};
use crate::contract::V5_MAX_MEMORY_BYTES;

/// Upper bound on a memory object: the widest ceiling any machine contract admits.
///
/// A descriptor is written and read without a contract in hand, so this is the absolute ceiling a
/// machine could ever ask for. Whether a size below it is allowed is the contract's decision, and
/// that check belongs where the contract is known rather than here: a v1 machine may not publish a
/// sixteen-gigabyte memory object merely because a v2 machine may.
pub const MAX_MEMORY_BYTES: u64 = V5_MAX_MEMORY_BYTES;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MemoryError {
    Wire(WireError),
    ZeroSize,
    SizeExceedsBound { size: u64, bound: u64 },
    NotPageAligned { size: u64, page_size: u32 },
    ZeroDigest,
    SizeMismatch { expected: u64, actual: u64 },
    DigestMismatch { expected: Digest, actual: Digest },
}

impl fmt::Display for MemoryError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Wire(error) => write!(formatter, "memory descriptor wire error: {error}"),
            Self::ZeroSize => formatter.write_str("memory size must be non-zero"),
            Self::SizeExceedsBound { size, bound } => {
                write!(formatter, "memory size {size} exceeds bound {bound}")
            }
            Self::NotPageAligned { size, page_size } => {
                write!(
                    formatter,
                    "memory size {size} is not a multiple of {page_size}"
                )
            }
            Self::ZeroDigest => formatter.write_str("memory digest cannot be all zero"),
            Self::SizeMismatch { expected, actual } => {
                write!(
                    formatter,
                    "memory object is {actual} bytes, expected {expected}"
                )
            }
            Self::DigestMismatch { expected, actual } => {
                write!(
                    formatter,
                    "memory digest {actual:?} does not match {expected:?}"
                )
            }
        }
    }
}

impl Error for MemoryError {}

impl From<WireError> for MemoryError {
    fn from(error: WireError) -> Self {
        Self::Wire(error)
    }
}

/// Identity and exact size of one immutable memory object.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MemoryDescriptor {
    digest: Digest,
    size: u64,
}

impl MemoryDescriptor {
    /// Creates a descriptor whose size is non-zero, bounded, and a multiple of `page_size`.
    ///
    /// # Errors
    ///
    /// Returns [`MemoryError::ZeroSize`], [`MemoryError::SizeExceedsBound`],
    /// [`MemoryError::NotPageAligned`], or [`MemoryError::ZeroDigest`].
    pub fn new(digest: Digest, size: u64, page_size: u32) -> Result<Self, MemoryError> {
        if size == 0 {
            return Err(MemoryError::ZeroSize);
        }
        if size > MAX_MEMORY_BYTES {
            return Err(MemoryError::SizeExceedsBound {
                size,
                bound: MAX_MEMORY_BYTES,
            });
        }
        if page_size == 0 || !size.is_multiple_of(u64::from(page_size)) {
            return Err(MemoryError::NotPageAligned { size, page_size });
        }
        if digest.is_zero() {
            return Err(MemoryError::ZeroDigest);
        }
        Ok(Self { digest, size })
    }

    #[must_use]
    pub const fn digest(&self) -> Digest {
        self.digest
    }

    #[must_use]
    pub const fn size(&self) -> u64 {
        self.size
    }

    /// Checks that an opened memory object has exactly the certified length.
    ///
    /// # Errors
    ///
    /// Returns [`MemoryError::SizeMismatch`] on any difference.
    pub const fn verify_length(&self, actual: u64) -> Result<(), MemoryError> {
        if actual == self.size {
            Ok(())
        } else {
            Err(MemoryError::SizeMismatch {
                expected: self.size,
                actual,
            })
        }
    }

    /// Checks that the Generation manifest and this descriptor agree exactly.
    ///
    /// # Errors
    ///
    /// Returns [`MemoryError::SizeMismatch`] or [`MemoryError::DigestMismatch`].
    pub fn verify_generation(&self, digest: Digest, size: u64) -> Result<(), MemoryError> {
        self.verify_length(size)?;
        if digest == self.digest {
            Ok(())
        } else {
            Err(MemoryError::DigestMismatch {
                expected: self.digest,
                actual: digest,
            })
        }
    }

    /// Hashes a complete in-memory image and compares length and digest.
    ///
    /// This is an installation or audit operation and is never run on the Launch path.
    ///
    /// # Errors
    ///
    /// Returns [`MemoryError::SizeMismatch`] or [`MemoryError::DigestMismatch`].
    pub fn verify_bytes(&self, bytes: &[u8]) -> Result<(), MemoryError> {
        self.verify_length(u64::try_from(bytes.len()).unwrap_or(u64::MAX))?;
        let actual = Digest::of(bytes);
        if actual == self.digest {
            Ok(())
        } else {
            Err(MemoryError::DigestMismatch {
                expected: self.digest,
                actual,
            })
        }
    }

    pub(crate) fn encode(&self, writer: &mut Writer) {
        writer.put_bytes(self.digest.as_bytes());
        writer.put_u64(self.size);
    }

    pub(crate) fn decode(reader: &mut Reader<'_>, page_size: u32) -> Result<Self, MemoryError> {
        let digest = Digest::from_bytes(reader.array()?);
        let size = reader.u64()?;
        Self::new(digest, size, page_size)
    }
}

#[cfg(test)]
mod tests;
