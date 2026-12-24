//! One of a command's two output pipes, as the bounded loop in [`super::pipes`] reads it.

#![allow(unsafe_code)]

use std::fs::File;
use std::io::{ErrorKind, Read as _};
use std::os::fd::{AsRawFd, OwnedFd, RawFd};

use crate::output::OutputBudget;

use super::pipes::{Streamed, readable};
use super::{OutputSink, RESIDENT_OUTPUT_BYTES, SinkFault};

/// The one stream identity carried alongside each source.
#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum Stream {
    Stdout,
    Stderr,
}

pub(super) struct Source {
    pub(super) file: File,
    stream: Stream,
    /// Bytes of the last count of the pipe that are not read yet. The pipe is counted when the
    /// child is seen to have exited and again when its group is found to hold no pipe.
    pub(super) owed: usize,
}

impl Source {
    pub(super) fn new(fd: OwnedFd, stream: Stream) -> Self {
        set_nonblocking(fd.as_raw_fd());
        Self {
            file: File::from(fd),
            stream,
            owed: 0,
        }
    }

    /// Bytes waiting in the pipe right now; zero when the kernel will not say.
    fn pending(&self) -> usize {
        let mut count: libc::c_int = 0;
        // SAFETY: `FIONREAD` writes one `int` through the pointer to the live local, on a
        // descriptor this source owns.
        let result = unsafe { libc::ioctl(self.file.as_raw_fd(), libc::FIONREAD, &raw mut count) };
        if result == 0 {
            usize::try_from(count).unwrap_or(0)
        } else {
            0
        }
    }

    /// Owes the caller everything in the pipe right now.
    pub(super) fn count_owed(&mut self) {
        self.owed = self.pending();
    }

    /// Stops owing what the pipe no longer holds.
    ///
    /// Only the output loop is meant to read the pipe, but a guest process that reaches the
    /// reading end can take bytes first. Bytes that are gone can never be read, and owing them
    /// would keep the loop asking for them without a wait until the command's deadline.
    pub(super) fn forgive_taken(&mut self) {
        self.owed = self.owed.min(self.pending());
    }

    pub(super) fn pollfd(&self) -> libc::pollfd {
        readable(self.file.as_raw_fd())
    }

    /// Reads at most this stream's share of the reserved room and delivers the admitted prefix.
    ///
    /// `ready` is the number of streams the current pass found readable, so the share always
    /// leaves room for the other readable stream in the same pass.
    pub(super) fn admit(
        &mut self,
        buffer: &mut [u8; RESIDENT_OUTPUT_BYTES],
        ready: usize,
        budget: &mut OutputBudget,
        sink: &mut impl OutputSink,
        observed: &mut Streamed,
    ) -> Result<bool, SinkFault> {
        let room = budget.room().div_ceil(ready).max(1).min(budget.room());
        let Some(read) = self.read(&mut buffer[..room]) else {
            return Ok(false);
        };
        if read == 0 {
            return Ok(true);
        }
        let reservation = budget.reserve(read);
        if reservation.admitted > 0 {
            let chunk = &buffer[..reservation.admitted];
            let delivered = u64::try_from(chunk.len()).unwrap_or(0);
            match self.stream {
                Stream::Stdout => {
                    sink.stdout(chunk)?;
                    observed.stdout_bytes = observed.stdout_bytes.saturating_add(delivered);
                }
                Stream::Stderr => {
                    sink.stderr(chunk)?;
                    observed.stderr_bytes = observed.stderr_bytes.saturating_add(delivered);
                }
            }
        }
        observed.limit_hit |= reservation.reached_limit;
        Ok(true)
    }

    /// Reads and drops bytes after the group was killed so a blocked writer can die.
    pub(super) fn discard(&mut self, buffer: &mut [u8; RESIDENT_OUTPUT_BYTES]) -> bool {
        self.read(buffer).is_some()
    }

    /// Returns the byte count, or `None` when the pipe reached its end or failed.
    fn read(&mut self, destination: &mut [u8]) -> Option<usize> {
        match self.file.read(destination) {
            Ok(0) => None,
            Ok(count) => {
                self.owed = self.owed.saturating_sub(count);
                Some(count)
            }
            Err(error)
                if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) =>
            {
                Some(0)
            }
            Err(_) => None,
        }
    }
}

fn set_nonblocking(fd: RawFd) {
    // SAFETY: `fcntl` with `F_SETFL` takes one integer flag word and only changes the file
    // status flags of the descriptor this loop owns.
    unsafe { libc::fcntl(fd, libc::F_SETFL, libc::O_NONBLOCK) };
}
