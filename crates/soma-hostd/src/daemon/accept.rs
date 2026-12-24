//! Taking the next connection, and what an accept that failed says about the listener.

use std::{
    os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd},
    thread,
    time::Duration,
};

use super::{DaemonError, errno};

/// The pause after an accept that failed for a reason that passes.
const BACKOFF: Duration = Duration::from_millis(50);

/// The next connection of `listener`, waited for through failures that pass.
pub(super) fn next(listener: &OwnedFd) -> Result<OwnedFd, DaemonError> {
    loop {
        // SAFETY: `accept4` only reads the listener descriptor; null address arguments are
        // permitted.
        let raw = unsafe {
            libc::accept4(
                listener.as_raw_fd(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                libc::SOCK_CLOEXEC,
            )
        };
        if raw >= 0 {
            // SAFETY: `raw` is a freshly accepted descriptor owned by nothing else.
            return Ok(unsafe { OwnedFd::from_raw_fd(raw) });
        }
        let errno = errno();
        if !passes(errno) {
            return Err(DaemonError::Accept(errno));
        }
        thread::sleep(BACKOFF);
    }
}

/// Whether an accept that failed with `errno` left the listener as good as it was.
const fn passes(errno: i32) -> bool {
    matches!(
        errno,
        libc::EMFILE
            | libc::ENFILE
            | libc::ENOBUFS
            | libc::ENOMEM
            | libc::ECONNABORTED
            | libc::EINTR
    )
}
