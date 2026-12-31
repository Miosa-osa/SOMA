//! Deadline-bounded Unix stream I/O without per-slice `setsockopt` storms.
//!
//! A fixed socket timeout restarts on every kernel wakeup, so a peer that trickles one byte at a
//! time would hold the host forever. Tracking an absolute deadline and refreshing `SO_RCVTIMEO` /
//! `SO_SNDTIMEO` only when the remaining budget has meaningfully dropped enforces the exact same
//! total deadline while issuing a single `setsockopt` per fast 4 MiB transfer instead of thousands.

use std::{
    io::{self, ErrorKind, Read, Write},
    os::unix::net::UnixStream,
    time::{Duration, Instant},
};

/// Largest slice handed to one blocking `write()` so a slow peer still returns promptly.
const WRITE_STEP: usize = 256 * 1024;
/// Minimum elapsed drift before re-issuing `setsockopt` when plenty of budget remains.
const MIN_REFRESH_DRIFT: Duration = Duration::from_millis(20);
/// Below this remaining budget, keep the kernel timeout tight for prompt expiry.
const TIGHT_BUDGET: Duration = Duration::from_millis(40);

/// Returns whether the cached socket timeout should be tightened to `left`.
fn should_refresh(last: Option<Duration>, left: Duration) -> bool {
    let Some(prev) = last else {
        return true;
    };
    if prev <= left {
        return false;
    }
    let drift = prev.saturating_sub(left);
    let threshold = (prev / 4).max(MIN_REFRESH_DRIFT);
    drift >= threshold || left <= TIGHT_BUDGET
}

/// Writes to a `UnixStream` under one absolute deadline across all partial writes.
pub(super) struct DeadlineWriter<'a> {
    stream: &'a UnixStream,
    deadline: Instant,
    last_timeout: Option<Duration>,
}

impl<'a> DeadlineWriter<'a> {
    pub(super) fn new(stream: &'a UnixStream, within: Duration) -> Self {
        Self {
            stream,
            deadline: Instant::now() + within,
            last_timeout: None,
        }
    }
}

impl Write for DeadlineWriter<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let left = self.deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(ErrorKind::TimedOut.into());
        }
        if should_refresh(self.last_timeout, left) {
            self.stream.set_write_timeout(Some(left))?;
            self.last_timeout = Some(left);
        }
        let step = bytes.len().min(WRITE_STEP);
        self.stream.write(&bytes[..step])
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Reads from a `UnixStream` under one absolute deadline across all partial reads.
pub(super) struct DeadlineReader<'a> {
    stream: &'a UnixStream,
    deadline: Instant,
    last_timeout: Option<Duration>,
}

impl<'a> DeadlineReader<'a> {
    pub(super) fn new(stream: &'a UnixStream, within: Duration) -> Self {
        Self {
            stream,
            deadline: Instant::now() + within,
            last_timeout: None,
        }
    }
}

impl Read for DeadlineReader<'_> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        let left = self.deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(ErrorKind::TimedOut.into());
        }
        if should_refresh(self.last_timeout, left) {
            self.stream.set_read_timeout(Some(left))?;
            self.last_timeout = Some(left);
        }
        self.stream.read(bytes)
    }
}
