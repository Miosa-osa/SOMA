//! Deadline-aware byte transport over the fixed vsock control port.
//!
//! The guest connects from its assigned CID to `VMADDR_CID_HOST` on
//! [`CONTROL_VSOCK_PORT`]; the resulting stream implements the protocol crate's `ControlIo`
//! with absolute deadlines mapped onto socket timeouts.
//! The same adapter works over any stream with timeouts, so tests use a Unix socket pair.

use std::io::{self, Read, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

use soma_guest::ControlIo;

use crate::pid1;
use crate::timings;

pub use soma_guest::CONTROL_VSOCK_PORT;
pub use vsock::connect_vsock;
use vsock::{errno_of, last_errno};

mod cid;
mod vsock;

#[cfg(test)]
use cid::{CID_POLL, FIRST_CID_POLL, await_cid_with, cid_polls};

pub(super) const MIN_TIMEOUT: Duration = Duration::from_millis(1);
/// Tight budget threshold below which socket timeouts are always refreshed verbatim.
const SHORT_TIMEOUT_FLOOR: Duration = Duration::from_millis(200);
/// Longest one read waits for the peer before the idle work runs and the read is taken again.
///
/// It is what an idle guest pays for not being asleep for good: one wake-up per slice.
pub const IDLE_SLICE: Duration = pid1::REAP_INTERVAL;

/// Redacted transport failure.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum IoFault {
    /// The absolute deadline elapsed before the operation completed.
    Expired,
    /// The socket failed or the peer closed it.
    Io,
    /// The transport was already poisoned.
    Poisoned,
}

/// Redacted vsock connection failure.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TransportError {
    /// The vsock device reported a CID other than the launch material's assignment.
    CidMismatch,
    /// The vsock device or socket could not be opened.
    Socket(i32),
    /// The host control endpoint refused the connection.
    Connect(i32),
}

/// A stream whose blocking operations accept a bounded timeout.
pub trait DeadlineStream: Read + Write {
    /// Bounds the next read.
    fn set_read_timeout(&mut self, timeout: Duration) -> io::Result<()>;
    /// Bounds the next write.
    fn set_write_timeout(&mut self, timeout: Duration) -> io::Result<()>;
    /// Closes both directions without waiting for the peer.
    fn close(&mut self);
}

impl DeadlineStream for UnixStream {
    fn set_read_timeout(&mut self, timeout: Duration) -> io::Result<()> {
        UnixStream::set_read_timeout(self, Some(timeout))
    }

    fn set_write_timeout(&mut self, timeout: Duration) -> io::Result<()> {
        UnixStream::set_write_timeout(self, Some(timeout))
    }

    fn close(&mut self) {
        let _ = self.shutdown(Shutdown::Both);
    }
}

/// `ControlIo` adapter that turns absolute deadlines into bounded stream operations.
///
/// Caches the active socket read/write timeouts so high-throughput chunked transfers do not
/// issue a `setsockopt` syscall on every read or write iteration.
#[derive(Debug)]
pub struct StreamIo<S: DeadlineStream> {
    stream: S,
    poisoned: bool,
    idle: fn(),
    last_read_timeout: Option<Duration>,
    last_write_timeout: Option<Duration>,
}

impl<S: DeadlineStream> StreamIo<S> {
    /// Wraps a connected stream.
    pub const fn new(stream: S) -> Self {
        Self {
            stream,
            poisoned: false,
            idle: || {},
            last_read_timeout: None,
            last_write_timeout: None,
        }
    }

    /// Runs `idle` each time a read has waited [`IDLE_SLICE`] for the peer and got nothing.
    ///
    /// The agent spends most of its life in one read, waiting for the next request,
    /// and this is how the work that must not wait for a request still gets done.
    #[must_use]
    pub const fn while_idle(mut self, idle: fn()) -> Self {
        self.idle = idle;
        self
    }

    fn remaining(&self, deadline: Instant) -> Result<Duration, IoFault> {
        if self.poisoned {
            return Err(IoFault::Poisoned);
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(IoFault::Expired);
        }
        Ok(remaining.max(MIN_TIMEOUT))
    }

    fn ensure_read_timeout(&mut self, want: Duration) -> Result<(), IoFault> {
        if needs_timeout_update(self.last_read_timeout, want) {
            self.stream
                .set_read_timeout(want)
                .map_err(|_| IoFault::Io)?;
            self.last_read_timeout = Some(want);
        }
        Ok(())
    }

    fn ensure_write_timeout(&mut self, want: Duration) -> Result<(), IoFault> {
        if needs_timeout_update(self.last_write_timeout, want) {
            self.stream
                .set_write_timeout(want)
                .map_err(|_| IoFault::Io)?;
            self.last_write_timeout = Some(want);
        }
        Ok(())
    }
}

fn needs_timeout_update(current: Option<Duration>, want: Duration) -> bool {
    let Some(prev) = current else {
        return true;
    };
    if prev == want {
        return false;
    }
    if want < SHORT_TIMEOUT_FLOOR || prev < SHORT_TIMEOUT_FLOOR {
        return true;
    }
    prev.abs_diff(want) > want / 4
}

impl<S: DeadlineStream> ControlIo for StreamIo<S> {
    type Error = IoFault;

    fn read_exact(&mut self, bytes: &mut [u8], deadline: Instant) -> Result<(), IoFault> {
        timings::transport_read(|| self.fill(bytes, deadline))
    }

    fn write_all(&mut self, bytes: &[u8], deadline: Instant) -> Result<(), IoFault> {
        timings::transport_write(|| self.drain(bytes, deadline))
    }

    fn poison(&mut self) {
        self.poisoned = true;
        self.stream.close();
    }
}

impl<S: DeadlineStream> StreamIo<S> {
    /// Fills the whole slice, recording nothing so the caller owns the accounting.
    fn fill(&mut self, bytes: &mut [u8], deadline: Instant) -> Result<(), IoFault> {
        let mut filled = 0;
        while filled < bytes.len() {
            let remaining = self.remaining(deadline)?;
            self.ensure_read_timeout(remaining.min(IDLE_SLICE))?;
            match self.stream.read(&mut bytes[filled..]) {
                Ok(0) => return Err(IoFault::Io),
                Ok(count) => filled += count,
                Err(error) if is_timeout(&error) => (self.idle)(),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => return Err(IoFault::Io),
            }
        }
        Ok(())
    }

    /// Writes the whole slice, recording nothing so the caller owns the accounting.
    fn drain(&mut self, bytes: &[u8], deadline: Instant) -> Result<(), IoFault> {
        let mut written = 0;
        while written < bytes.len() {
            let remaining = self.remaining(deadline)?;
            self.ensure_write_timeout(remaining)?;
            match self.stream.write(&bytes[written..]) {
                Ok(0) => return Err(IoFault::Io),
                Ok(count) => written += count,
                Err(error) if is_timeout(&error) => return Err(IoFault::Expired),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => return Err(IoFault::Io),
            }
        }
        Ok(())
    }
}

fn is_timeout(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
    )
}

#[cfg(test)]
mod tests;
