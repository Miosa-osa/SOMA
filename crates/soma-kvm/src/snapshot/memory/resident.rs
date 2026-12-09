//! An anonymous guest-RAM mapping opted into transparent huge pages (`MADV_HUGEPAGE`).
//!
//! Regular sandboxes use [`super::PrivateMapping`] so many Instances share clean page-cache
//! pages of `memory.raw`. Dedicated CI runner VMs can opt into [`ResidentMapping`]: an
//! anonymous `MAP_NORESERVE` range advised with `MADV_HUGEPAGE` into which only the non-hole
//! data extents of `memory.raw` are copied before the vCPU starts. Sparse zero holes stay
//! unfaulted until guest workloads touch them, at which point Linux backs them with 2 MiB
//! transparent huge pages (cutting 4 KiB EPT/TLB misses by 512x).
//!
//! `madvise(MADV_HUGEPAGE)` is best effort: on a kernel built without THP or configured with
//! `transparent_hugepage=never`, the mapping stays valid with standard 4 KiB pages.

use std::{
    fs::File,
    os::fd::AsRawFd,
    ptr::{self, NonNull},
};

use super::mapping::{MappingError, MappingOperation};

#[cfg(test)]
mod tests;

/// Chunk size for `pread` copies into the anonymous mapping (2 MiB, matching `x86_64` THP size).
const COPY_CHUNK_BYTES: usize = 2 * 1024 * 1024;

/// One anonymous private mapping advised with `MADV_HUGEPAGE` and populated from a memory image.
#[derive(Debug)]
pub struct ResidentMapping {
    base: NonNull<u8>,
    len: usize,
}

impl ResidentMapping {
    /// Maps `len` bytes anonymously with `MADV_HUGEPAGE` and copies the first `len` bytes of
    /// `file` into the range, skipping sparse zero holes via `SEEK_DATA`/`SEEK_HOLE` when the
    /// filesystem supports them.
    ///
    /// # Errors
    ///
    /// Returns a typed [`MappingError`] for zero or oversized lengths, a non-regular or
    /// too-short file, or a failing `fstat`, `mmap`, or `pread`.
    pub fn map(file: &File, len: u64) -> Result<Self, MappingError> {
        if len == 0 {
            return Err(MappingError::ZeroLength);
        }
        let mapped_len = usize::try_from(len)
            .ok()
            .filter(|value| isize::try_from(*value).is_ok())
            .ok_or(MappingError::LengthExceedsAddressSpace(len))?;
        let metadata = file.metadata().map_err(|error| MappingError::Io {
            operation: MappingOperation::Metadata,
            errno: error.raw_os_error().unwrap_or(0),
        })?;
        if !metadata.is_file() {
            return Err(MappingError::NotRegularFile);
        }
        if metadata.len() < len {
            return Err(MappingError::FileShorterThanMapping {
                file_len: metadata.len(),
                requested: len,
            });
        }
        // SAFETY: An anonymous private mapping with a null hint chooses an unused range with no
        // aliasing requirements; `mapped_len` is non-zero and fits in `isize`; `MAP_FAILED` is
        // checked before retaining `base`, and `Drop` unmaps it exactly once.
        let raw = unsafe {
            libc::mmap(
                ptr::null_mut(),
                mapped_len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE,
                -1,
                0,
            )
        };
        if raw == libc::MAP_FAILED {
            return Err(MappingError::Io {
                operation: MappingOperation::Mmap,
                errno: std::io::Error::last_os_error().raw_os_error().unwrap_or(0),
            });
        }
        let base = NonNull::new(raw.cast::<u8>()).ok_or(MappingError::Io {
            operation: MappingOperation::Mmap,
            errno: 0,
        })?;
        let mapping = Self {
            base,
            len: mapped_len,
        };
        // Best-effort THP opt-in: advisory failure never invalidates the mapping.
        // SAFETY: `base` and `len` are the exact live mapping just returned by `mmap`.
        let _ignored = unsafe {
            libc::madvise(
                mapping.base.as_ptr().cast(),
                mapping.len,
                libc::MADV_HUGEPAGE,
            )
        };
        mapping.populate_from(file)?;
        Ok(mapping)
    }

    /// Populates the anonymous range from `file`, skipping sparse holes so untouched zero pages
    /// remain unallocated until touched by the guest.
    fn populate_from(&self, file: &File) -> Result<(), MappingError> {
        let fd = file.as_raw_fd();
        let total = u64::try_from(self.len).unwrap_or(u64::MAX);
        let mut cursor = 0_u64;
        while cursor < total {
            let Some((data_start, data_end)) = next_data_extent(fd, cursor, total) else {
                // Remaining tail is a sparse hole; anonymous pages already read as zero.
                break;
            };
            self.copy_range(fd, data_start, data_end)?;
            cursor = data_end;
        }
        Ok(())
    }

    /// Copies `[start, end)` from `fd` into `self.base[start..end]` via bounded `pread` calls.
    fn copy_range(&self, fd: libc::c_int, start: u64, end: u64) -> Result<(), MappingError> {
        let mut offset =
            usize::try_from(start).map_err(|_| MappingError::LengthExceedsAddressSpace(start))?;
        let limit =
            usize::try_from(end).map_err(|_| MappingError::LengthExceedsAddressSpace(end))?;
        while offset < limit {
            let chunk = COPY_CHUNK_BYTES.min(limit - offset);
            let file_off = libc::off_t::try_from(offset)
                .map_err(|_| MappingError::LengthExceedsAddressSpace(offset as u64))?;
            // SAFETY: `[offset, offset + chunk)` lies strictly within `[0, self.len]` of the
            // exclusively owned live anonymous mapping, and `fd` is a valid regular file.
            let read =
                unsafe { libc::pread(fd, self.base.as_ptr().add(offset).cast(), chunk, file_off) };
            if read < 0 {
                let errno = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
                if errno == libc::EINTR {
                    continue;
                }
                return Err(MappingError::Io {
                    operation: MappingOperation::Read,
                    errno,
                });
            }
            let got = usize::try_from(read).unwrap_or(0);
            if got == 0 {
                return Err(MappingError::Io {
                    operation: MappingOperation::Read,
                    errno: 0,
                });
            }
            offset += got;
        }
        Ok(())
    }

    #[must_use]
    pub const fn len(&self) -> usize {
        self.len
    }

    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Host address of the mapping, suitable for KVM memory-slot registration.
    #[must_use]
    pub const fn as_ptr(&self) -> *mut u8 {
        self.base.as_ptr()
    }

    #[must_use]
    pub fn as_slice(&self) -> &[u8] {
        // SAFETY: `base` points to `len` mapped, readable, initialized/zero-backed bytes owned
        // exclusively by `self`.
        unsafe { std::slice::from_raw_parts(self.base.as_ptr(), self.len) }
    }

    /// Releases the mapped range to a caller that takes over unmapping it exactly once.
    #[must_use]
    pub fn into_raw(self) -> (*mut u8, usize) {
        let this = std::mem::ManuallyDrop::new(self);
        (this.base.as_ptr(), this.len)
    }
}

/// Finds the next `[start, end)` non-hole data extent at or after `cursor` within `0..total`.
/// Falls back to `(cursor, total)` when the filesystem does not support `SEEK_DATA`/`SEEK_HOLE`.
fn next_data_extent(fd: libc::c_int, cursor: u64, total: u64) -> Option<(u64, u64)> {
    let Ok(off) = libc::off_t::try_from(cursor) else {
        return Some((cursor, total));
    };
    // SAFETY: `lseek` on an open regular file descriptor with `SEEK_DATA` has no pointer
    // preconditions; errors are checked before converting the offset.
    let data = unsafe { libc::lseek(fd, off, libc::SEEK_DATA) };
    if data < 0 {
        let errno = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
        if errno == libc::ENXIO {
            return None;
        }
        return Some((cursor, total));
    }
    let data_start = u64::try_from(data).ok()?.min(total);
    if data_start >= total {
        return None;
    }
    // SAFETY: `lseek` with `SEEK_HOLE` starting at the validated `data_start` offset.
    let hole = unsafe { libc::lseek(fd, data, libc::SEEK_HOLE) };
    let data_end = if hole < 0 {
        total
    } else {
        u64::try_from(hole).map_or(total, |end| end.min(total))
    };
    if data_end <= data_start {
        return Some((data_start, total));
    }
    Some((data_start, data_end))
}

impl Drop for ResidentMapping {
    fn drop(&mut self) {
        // SAFETY: `base` and `len` are exactly the range returned by `mmap` in `map`, and
        // `Drop` runs at most once because `into_raw` consumes `self` via `ManuallyDrop`.
        let _ignored = unsafe { libc::munmap(self.base.as_ptr().cast(), self.len) };
    }
}
