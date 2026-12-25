//! An exclusive lock on one byte of a file, held by its open file description.

#![allow(unsafe_code)]
#![allow(clippy::cast_possible_truncation)] // `F_WRLCK` is 1, and `l_type` is a short.

use std::{
    io,
    os::fd::{AsRawFd as _, BorrowedFd},
};

/// Takes the lock on the byte at `offset`, or answers `false` when another open of the file has it.
///
/// As with `flock`, a duplicated or passed descriptor shares the lock, and the kernel lets it go
/// with the last of them. The byte need not exist, and the file must be open for writing.
///
/// # Errors
///
/// Returns the kernel's error for a file that cannot be locked.
pub fn try_lock_byte(file: BorrowedFd<'_>, offset: i64) -> io::Result<bool> {
    // SAFETY: `flock` is a plain C struct of integers, for which all zeroes is a valid value. A
    // zero `l_whence` is `SEEK_SET`, and `F_OFD_SETLK` requires a zero `l_pid`.
    let mut lock: libc::flock = unsafe { std::mem::zeroed() };
    lock.l_type = libc::F_WRLCK as libc::c_short;
    lock.l_start = offset;
    lock.l_len = 1;
    // SAFETY: `file` is open for the whole call, and `F_OFD_SETLK` reads one `flock` through the
    // pointer, which outlives the call, and keeps no reference to it.
    let taken = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_OFD_SETLK, &raw const lock) };
    if taken == 0 {
        return Ok(true);
    }
    let error = io::Error::last_os_error();
    match error.raw_os_error() {
        Some(libc::EAGAIN | libc::EACCES) => Ok(false),
        _ => Err(error),
    }
}
