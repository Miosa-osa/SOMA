//! Copy-on-write `FICLONE` reflink for checkpoint block capture on Linux.
//!
//! When the live block backing file and the broker's empty staging file live on the same
//! reflink-capable filesystem (such as XFS with `reflink=1` or btrfs) and share the exact
//! declared disk capacity, `FICLONE` captures a point-in-time copy-on-write snapshot in O(metadata)
//! time while the guest is paused.
//! Unsupported filesystems and cross-device staging fall back cleanly to sparse block copying;
//! real I/O and out-of-space errors fail closed.

use std::{fs::File, io, os::fd::AsRawFd as _};

use super::super::{Artifact, SnapshotError};

/// Whether a block artifact was captured by `FICLONE` or needs sparse copying.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ReflinkOutcome {
    /// `dest` is now a copy-on-write clone of `source` with exact length `expected_size`.
    Cloned,
    /// Reflink is unsupported for this source/destination pair; caller must copy bytes.
    Unsupported,
}

/// Attempts an instant copy-on-write `FICLONE` from `source` into empty `dest`.
///
/// Only attempts `FICLONE` when `source`'s apparent length already equals `expected_size`,
/// avoiding `ftruncate` (which is denied by the steady-state seccomp filter).
pub(super) fn try_reflink(
    artifact: Artifact,
    source: &File,
    dest: &File,
    expected_size: u64,
) -> Result<ReflinkOutcome, SnapshotError> {
    let source_len = source
        .metadata()
        .map_err(|error| SnapshotError::io(artifact, "inspect checkpoint source disk", &error))?
        .len();
    if source_len != expected_size {
        return Ok(ReflinkOutcome::Unsupported);
    }
    // SAFETY: `FICLONE` takes the source descriptor as its integer argument. Both `source`
    // and `dest` are open regular files live for the duration of the ioctl, and `dest` was
    // validated as an empty private staging file by `validate_targets`.
    let rc = unsafe { libc::ioctl(dest.as_raw_fd(), libc::FICLONE, source.as_raw_fd()) };
    if rc == 0 {
        let cloned_len = dest
            .metadata()
            .map_err(|error| {
                SnapshotError::io(artifact, "inspect reflinked checkpoint file", &error)
            })?
            .len();
        if cloned_len != expected_size {
            return Err(SnapshotError::NotQuiescent(
                "reflinked checkpoint disk size mismatch",
            ));
        }
        return Ok(ReflinkOutcome::Cloned);
    }
    let error = io::Error::last_os_error();
    if is_fallback_errno(error.raw_os_error()) {
        return Ok(ReflinkOutcome::Unsupported);
    }
    Err(SnapshotError::io(
        artifact,
        "clone checkpoint staging file",
        &error,
    ))
}

/// Errnos indicating `FICLONE` is unavailable for this file pair rather than a hard I/O fault.
pub(super) const fn is_fallback_errno(errno: Option<i32>) -> bool {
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
