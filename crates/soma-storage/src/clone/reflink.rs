//! Direct Linux `FICLONE` helper for cloning between two already-open regular files.

use std::io;
use std::os::fd::{AsRawFd, BorrowedFd};

/// Outcome of an in-place Linux `FICLONE` copy-on-write clone between two open files.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReflinkOutcome {
    /// `dest` now shares `source`'s extents copy-on-write.
    Cloned,
    /// Reflink is unsupported for this file pair; the caller must copy bytes instead.
    Unsupported,
}

/// Attempts an instant Linux `FICLONE` copy-on-write clone from `source` into `dest`.
///
/// Returns [`ReflinkOutcome::Unsupported`] only when the kernel reports that reflink is
/// unavailable for this file or mount pair (`EOPNOTSUPP`, `EXDEV`, `EINVAL`, `EISDIR`, `EBADF`,
/// `ENOTTY`). Real I/O, permission, or out-of-space faults are returned as errors.
///
/// # Errors
///
/// Propagates any non-fallback `ioctl` error.
pub fn reflink_file(source: BorrowedFd<'_>, dest: BorrowedFd<'_>) -> io::Result<ReflinkOutcome> {
    // SAFETY: `FICLONE` takes the source descriptor as its integer argument; both `source` and
    // `dest` are valid open descriptors borrowed for the duration of the `ioctl`.
    let rc = unsafe { libc::ioctl(dest.as_raw_fd(), libc::FICLONE, source.as_raw_fd()) };
    if rc == 0 {
        return Ok(ReflinkOutcome::Cloned);
    }
    let error = io::Error::last_os_error();
    if is_fallback_errno(error.raw_os_error()) {
        return Ok(ReflinkOutcome::Unsupported);
    }
    Err(error)
}

/// Whether `errno` indicates `FICLONE` is unavailable rather than a hard I/O or quota fault.
#[must_use]
pub const fn is_fallback_errno(errno: Option<i32>) -> bool {
    matches!(
        errno,
        Some(
            libc::EOPNOTSUPP
                | libc::EXDEV
                | libc::EINVAL
                | libc::EISDIR
                | libc::EBADF
                | libc::ENOTTY
        )
    )
}

#[cfg(test)]
mod tests {
    use super::is_fallback_errno;

    #[test]
    fn fallback_classification_distinguishes_unsupported_from_io_faults() {
        for errno in [
            libc::EOPNOTSUPP,
            libc::EXDEV,
            libc::EINVAL,
            libc::EISDIR,
            libc::EBADF,
            libc::ENOTTY,
        ] {
            assert!(is_fallback_errno(Some(errno)), "errno {errno}");
        }
        for errno in [libc::ENOSPC, libc::EDQUOT, libc::EIO, libc::EPERM] {
            assert!(!is_fallback_errno(Some(errno)), "errno {errno}");
        }
        assert!(!is_fallback_errno(None));
    }
}
