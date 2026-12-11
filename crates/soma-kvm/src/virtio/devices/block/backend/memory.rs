//! In-memory block backend for portable unit tests; never used in production.

use std::io;

use super::{BackendError, BlockBackend, in_range};

/// A host-heap store for tests; never used in production.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct MemoryBackend {
    pub bytes: Vec<u8>,
    pub read_only: bool,
    pub flushes: u32,
    /// When set, reads return this many bytes fewer than asked.
    pub short_by: usize,
    /// When set, every operation fails with this kind.
    pub fail: Option<io::ErrorKind>,
}

impl MemoryBackend {
    /// A zero-filled store of `sectors` sectors.
    #[must_use]
    pub fn zeroed(sectors: usize, read_only: bool) -> Self {
        Self {
            bytes: vec![0; sectors * 512],
            read_only,
            ..Self::default()
        }
    }
}

impl BlockBackend for MemoryBackend {
    fn capacity_bytes(&self) -> u64 {
        u64::try_from(self.bytes.len()).unwrap_or(u64::MAX)
    }

    fn read_only(&self) -> bool {
        self.read_only
    }

    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<usize, BackendError> {
        if let Some(kind) = self.fail {
            return Err(BackendError::Io(kind));
        }
        in_range(self.capacity_bytes(), offset, buf.len())?;
        let start = usize::try_from(offset).map_err(|_| BackendError::OutOfRange)?;
        let take = buf.len().saturating_sub(self.short_by);
        buf[..take].copy_from_slice(&self.bytes[start..start + take]);
        Ok(take)
    }

    fn write_at(&mut self, offset: u64, data: &[u8]) -> Result<usize, BackendError> {
        if let Some(kind) = self.fail {
            return Err(BackendError::Io(kind));
        }
        if self.read_only {
            return Err(BackendError::ReadOnly);
        }
        in_range(self.capacity_bytes(), offset, data.len())?;
        let start = usize::try_from(offset).map_err(|_| BackendError::OutOfRange)?;
        let take = data.len().saturating_sub(self.short_by);
        self.bytes[start..start + take].copy_from_slice(&data[..take]);
        Ok(take)
    }

    fn flush(&mut self) -> Result<(), BackendError> {
        if let Some(kind) = self.fail {
            return Err(BackendError::Io(kind));
        }
        if self.read_only {
            return Err(BackendError::ReadOnly);
        }
        self.flushes = self.flushes.saturating_add(1);
        Ok(())
    }
}
