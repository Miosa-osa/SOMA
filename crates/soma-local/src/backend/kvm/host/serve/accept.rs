//! An accept that failed while the listener is as good as it was.

use std::{
    io, iter,
    os::unix::net::{UnixListener, UnixStream},
    thread,
    time::Duration,
};

/// How long a host waits before it accepts again.
const BACKOFF: Duration = Duration::from_millis(50);

/// The connections of `listener` until it fails for good.
pub(super) fn connections(listener: &UnixListener) -> impl Iterator<Item = UnixStream> + '_ {
    iter::from_fn(move || {
        loop {
            match listener.accept() {
                Ok((stream, _)) => return Some(stream),
                Err(error) if waited_out(&error) => {}
                Err(_) => return None,
            }
        }
    })
}

/// Waits and answers `true` after a failure that passes, such as a process or a host out of
/// descriptors or memory. It says nothing about the machine, which must not be released for it.
/// Any other failure, a listener that was shut down included, is answered `false` at once.
pub(super) fn waited_out(error: &io::Error) -> bool {
    let passes = matches!(
        error.raw_os_error(),
        Some(libc::EMFILE | libc::ENFILE | libc::ENOBUFS | libc::ENOMEM | libc::ECONNABORTED)
    );
    if passes {
        thread::sleep(BACKOFF);
    }
    passes
}
