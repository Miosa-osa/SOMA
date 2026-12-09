//! Block backends accept only validated byte ranges from the request parser.

use std::fmt;

#[cfg(unix)]
use crate::head_reads::HeadReadsHandle;

#[cfg(unix)]
use std::fs::File;
use std::io;

/// Why a backend operation failed; carries no host path or descriptor.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BackendError {
    /// The host I/O failed with this kind.
    Io(io::ErrorKind),
    /// The store is read-only.
    ReadOnly,
    /// The validated range is outside the store; a device bug if it happens.
    OutOfRange,
}

impl fmt::Display for BackendError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "block backend failed: {self:?}")
    }
}

impl std::error::Error for BackendError {}

impl From<io::Error> for BackendError {
    fn from(error: io::Error) -> Self {
        Self::Io(error.kind())
    }
}

/// A byte-addressed store behind one block device.
///
/// Callers pass only ranges already checked against `capacity_bytes`; an
/// implementation still rejects anything outside its store.
pub trait BlockBackend {
    /// Total bytes; a multiple of the sector size.
    fn capacity_bytes(&self) -> u64;
    /// Whether writes and flushes are refused.
    fn read_only(&self) -> bool;
    /// Fills `buf` from `offset`; returns bytes read (short reads are errors upstream).
    ///
    /// # Errors
    /// Returns the typed failure.
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<usize, BackendError>;
    /// Writes `data` at `offset`; returns bytes written.
    ///
    /// # Errors
    /// Returns the typed failure.
    fn write_at(&mut self, offset: u64, data: &[u8]) -> Result<usize, BackendError>;
    /// Makes completed writes durable, or succeeds without host `sync_data` when an ephemeral
    /// writeback backend opted out of guest flush durability.
    ///
    /// # Errors
    /// Returns the typed failure.
    fn flush(&mut self) -> Result<(), BackendError>;
    /// Unconditionally persists completed writes to host storage (used for checkpoints and volume
    /// detach even if guest-initiated flushes are relaxed on an ephemeral overlay).
    ///
    /// # Errors
    /// Returns the typed failure.
    fn sync_durable(&mut self) -> Result<(), BackendError> {
        self.flush()
    }
    /// Exposes the underlying host file when this backend is file-backed.
    #[cfg(unix)]
    fn backing_file(&self) -> Option<&File> {
        None
    }
}

fn in_range(capacity: u64, offset: u64, len: usize) -> Result<(), BackendError> {
    let len = u64::try_from(len).map_err(|_| BackendError::OutOfRange)?;
    match offset.checked_add(len) {
        Some(end) if end <= capacity => Ok(()),
        _ => Err(BackendError::OutOfRange),
    }
}

/// Positional I/O on a raw image file.
///
/// The capacity is the file length rounded down to whole sectors at open
/// time; the device never grows the file.
#[cfg(unix)]
pub struct FileBackend {
    file: File,
    capacity: u64,
    read_only: bool,
    /// Opt-in ephemeral writeback mode: guest `VIRTIO_BLK_T_FLUSH` completes in host page cache
    /// without calling `sync_data()`. Default `false` preserves strict durability.
    no_flush: bool,
    /// Where the ranges a guest reads from this file are recorded, when a session asked for
    /// them. A backend nothing watches reads exactly as it did before.
    reads: Option<HeadReadsHandle>,
}

#[cfg(unix)]
impl FileBackend {
    /// Wraps an already-open file; `read_only` refuses writes regardless of
    /// how the file was opened.
    ///
    /// # Errors
    /// Fails when the length cannot be read.
    pub fn new(file: File, read_only: bool) -> io::Result<Self> {
        Self::open(file, read_only, None)
    }

    /// Opts this backend into ephemeral writeback mode where guest `VIRTIO_BLK_T_FLUSH` requests
    /// return `Ok(())` without calling host `sync_data()`.
    ///
    /// Callers must enable this only on ephemeral CI scratch overlays, never on durable volumes.
    #[must_use]
    pub const fn with_no_flush(mut self, no_flush: bool) -> Self {
        self.no_flush = no_flush;
        self
    }

    /// Whether guest-initiated flushes skip host `sync_data()`.
    #[must_use]
    pub const fn no_flush(&self) -> bool {
        self.no_flush
    }

    /// Wraps an already-open head and records the ranges a guest reads from it.
    ///
    /// A head is a `FICLONE`, so its pages are shared with the template but its page cache is
    /// not: the first read of a fresh head faults every page it touches in from the device.
    /// Recording which ranges those were is what lets the next head for the same Generation be
    /// warmed while it is prepared instead of while the guest waits.
    ///
    /// # Errors
    /// Fails when the length cannot be read.
    pub fn recording(file: File, read_only: bool, reads: HeadReadsHandle) -> io::Result<Self> {
        Self::open(file, read_only, Some(reads))
    }

    fn open(file: File, read_only: bool, reads: Option<HeadReadsHandle>) -> io::Result<Self> {
        let len = file.metadata()?.len();
        let capacity = len - len % super::request::SECTOR_SIZE;
        Ok(Self {
            file,
            capacity,
            read_only,
            no_flush: false,
            reads,
        })
    }
}

#[cfg(unix)]
impl BlockBackend for FileBackend {
    fn capacity_bytes(&self) -> u64 {
        self.capacity
    }

    fn read_only(&self) -> bool {
        self.read_only
    }

    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<usize, BackendError> {
        use std::os::unix::fs::FileExt;
        in_range(self.capacity, offset, buf.len())?;
        self.file.read_exact_at(buf, offset)?;
        // Recorded after the read returned, so a read that failed is not part of the warm set.
        if let Some(reads) = &self.reads {
            let len = u64::try_from(buf.len()).unwrap_or(u64::MAX);
            crate::head_reads::record(reads, offset, len);
        }
        Ok(buf.len())
    }

    fn write_at(&mut self, offset: u64, data: &[u8]) -> Result<usize, BackendError> {
        use std::os::unix::fs::FileExt;
        if self.read_only {
            return Err(BackendError::ReadOnly);
        }
        in_range(self.capacity, offset, data.len())?;
        self.file.write_all_at(data, offset)?;
        Ok(data.len())
    }

    fn flush(&mut self) -> Result<(), BackendError> {
        if self.read_only {
            return Err(BackendError::ReadOnly);
        }
        if self.no_flush {
            return Ok(());
        }
        self.file.sync_data()?;
        Ok(())
    }

    fn sync_durable(&mut self) -> Result<(), BackendError> {
        if self.read_only {
            return Err(BackendError::ReadOnly);
        }
        self.file.sync_data()?;
        Ok(())
    }

    fn backing_file(&self) -> Option<&File> {
        Some(&self.file)
    }
}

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

mod detached;

// The same gate every item inside carries: a Detached backend exists for the
// prepared-worker seam, which is Linux x86_64 plus the portable tests.
#[cfg(any(test, all(target_os = "linux", target_arch = "x86_64")))]
pub use detached::Detached;

#[cfg(all(test, unix))]
mod reads_tests;
