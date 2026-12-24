//! The single bounded poll loop over one child's standard output and standard error.
//!
//! There is no queue and no reader thread: both pipes are polled together and every read goes
//! into one reused fixed buffer whose length is [`RESIDENT_OUTPUT_BYTES`].
//! [`OutputBudget::room`] bounds each read to the unspent allowance plus one probe byte, so the
//! agent's resident memory for a command is the fixed buffer plus at most one admitted chunk,
//! whatever the child produces.
//! The moment the allowance is reached or the sink fails, the complete process group is killed
//! and the loop switches to a drain that is bounded by [`KILL_GRACE`].
//!
//! The child's own exit is polled with the pipes. A pipe stays open for as long as any process
//! holds it, and a daemon the command started on purpose holds it for good, so once the child
//! has exited the loop waits [`EXIT_DRAIN`] for anything more and then stops: the command is
//! over, and its status is the child's.
//! That bound is on waiting for holders outside the command's process group only. What the
//! pipes held when the child exited is the command's own output and is owed to the caller, so
//! it is read out however long the sink takes, up to the output allowance and the command's
//! deadline. A process the child left in its own group with a pipe still open (see
//! [`super::writers`]) is the command still writing, so the loop reads on until that process
//! lets go or the deadline ends the command as a timeout.

#![allow(unsafe_code)]

use std::fs::File;
use std::io::{ErrorKind, Read as _};
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::process::{ChildStderr, ChildStdout};
use std::time::{Duration, Instant};

use crate::descendants;
use crate::output::OutputBudget;
use crate::pid1;

use super::lapse::{Lapse, lapse};
use super::writers::Pipes;
use super::{EXIT_DRAIN, KILL_GRACE, OutputSink, RESIDENT_OUTPUT_BYTES, SinkFault, TIMEOUT_DRAIN};

/// Upper bound on one `poll` wait so a lost wake-up cannot stall the loop.
const POLL_CEILING_MILLIS: libc::c_int = 250;

/// The one stream identity carried alongside each source.
#[derive(Clone, Copy, Eq, PartialEq)]
enum Stream {
    Stdout,
    Stderr,
}

/// What the bounded loop observed.
pub(super) struct Streamed {
    pub(super) limit_hit: bool,
    pub(super) timed_out: bool,
    pub(super) sink_failed: bool,
    pub(super) stdout_bytes: u64,
    pub(super) stderr_bytes: u64,
    pub(super) kill_by: Instant,
}

struct Source {
    file: File,
    stream: Stream,
    /// Bytes that were in the pipe when the child was seen to have exited and are not read yet.
    owed: usize,
}

/// Streams admitted output into `sink` until both pipes close, the child behind `exit` has
/// exited and been drained, or a bound is reached.
pub(super) fn stream(
    (stdout, stderr): (Option<ChildStdout>, Option<ChildStderr>),
    budget: &mut OutputBudget,
    sink: &mut impl OutputSink,
    deadline: Instant,
    process_group: i32,
    exit: Option<&OwnedFd>,
) -> Streamed {
    let mut sources: Vec<Source> = [
        stdout.map(|pipe| Source::new(OwnedFd::from(pipe), Stream::Stdout)),
        stderr.map(|pipe| Source::new(OwnedFd::from(pipe), Stream::Stderr)),
    ]
    .into_iter()
    .flatten()
    .collect();
    let pipes = Pipes::of(sources.iter().map(|source| &source.file));
    let mut observed = Streamed {
        limit_hit: false,
        timed_out: false,
        sink_failed: false,
        stdout_bytes: 0,
        stderr_bytes: 0,
        kill_by: deadline,
    };
    let mut buffer = [0_u8; RESIDENT_OUTPUT_BYTES];
    let mut killed = false;
    // The exit is watched until it is seen once; a descriptor that stayed in the set after
    // that would be readable forever and turn the drain into a spin.
    let mut exit = exit.map(AsRawFd::as_raw_fd);
    let mut exited = false;
    // No drain, whatever started it, may run later than this: the report has a deadline too.
    let last_drain = deadline + TIMEOUT_DRAIN;
    while !sources.is_empty() {
        // A long command must not keep the guest's exited orphans waiting for its own end.
        pid1::reap_due();
        let timeout = match wait_millis(observed.kill_by) {
            Some(timeout) => timeout,
            None if killed => break,
            None => match lapse(exited, owed(&sources), deadline, || {
                pipes.held_in(process_group)
            }) {
                Lapse::Done => break,
                // Those bytes are already in the pipes, so they are read without waiting.
                Lapse::ReadOn => 0,
                Lapse::WaitOn => {
                    observed.kill_by = (Instant::now() + EXIT_DRAIN).min(deadline);
                    continue;
                }
                Lapse::TimedOut => {
                    observed.timed_out = true;
                    killed = true;
                    kill(&mut observed, process_group, TIMEOUT_DRAIN, last_drain);
                    continue;
                }
            },
        };
        let mut fds: Vec<libc::pollfd> = sources.iter().map(Source::pollfd).collect();
        fds.extend(exit.map(readable));
        if !poll(&mut fds, timeout) {
            continue;
        }
        if exit.is_some() && fds.pop().is_some_and(|fd| fd.revents != 0) {
            exit = None;
            exited = true;
            // A pipe is first in, first out and only this loop reads it, so everything the
            // child wrote is within the bytes pending now, whoever else still holds the pipe.
            for source in &mut sources {
                source.owed = source.pending();
            }
            if !killed {
                observed.kill_by = observed.kill_by.min(Instant::now() + EXIT_DRAIN);
            }
        }
        // Every ready stream reads a share of the remaining room in this pass, so a fast
        // writer on one pipe cannot spend the whole allowance before the other is read.
        let ready = fds.iter().filter(|fd| fd.revents != 0).count().max(1);
        let mut index = 0;
        while index < sources.len() {
            if fds[index].revents == 0 {
                index += 1;
                continue;
            }
            let outcome = if killed {
                Ok(sources[index].discard(&mut buffer))
            } else {
                sources[index].admit(&mut buffer, ready, budget, sink, &mut observed)
            };
            observed.sink_failed |= outcome.is_err();
            let open = outcome.unwrap_or(false);
            if (observed.sink_failed || observed.limit_hit) && !killed {
                killed = true;
                kill(&mut observed, process_group, KILL_GRACE, last_drain);
            }
            if open {
                index += 1;
            } else {
                sources.remove(index);
                fds.remove(index);
            }
        }
    }
    observed
}

fn owed(sources: &[Source]) -> bool {
    sources.iter().any(|source| source.owed > 0)
}

fn kill(observed: &mut Streamed, process_group: i32, drain: Duration, last_drain: Instant) {
    descendants::kill_group(process_group);
    observed.kill_by = (Instant::now() + drain).min(last_drain);
}

const fn readable(fd: RawFd) -> libc::pollfd {
    libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    }
}

/// Returns the bounded `poll` timeout, or `None` when the current bound has elapsed.
fn wait_millis(until: Instant) -> Option<libc::c_int> {
    let remaining = until.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return None;
    }
    let millis = libc::c_int::try_from(remaining.as_millis().max(1)).unwrap_or(POLL_CEILING_MILLIS);
    Some(millis.min(POLL_CEILING_MILLIS))
}

/// Waits for readiness and returns whether the caller should inspect `fds`.
fn poll(fds: &mut [libc::pollfd], timeout: libc::c_int) -> bool {
    let count = libc::nfds_t::try_from(fds.len()).unwrap_or(0);
    // SAFETY: the pointer and count describe exactly the caller's live slice of `pollfd`
    // values, each holding a descriptor this loop owns for the duration of the call.
    let ready = unsafe { libc::poll(fds.as_mut_ptr(), count, timeout) };
    ready > 0
}

impl Source {
    fn new(fd: OwnedFd, stream: Stream) -> Self {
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

    fn pollfd(&self) -> libc::pollfd {
        readable(self.file.as_raw_fd())
    }

    /// Reads at most this stream's share of the reserved room and delivers the admitted prefix.
    ///
    /// `ready` is the number of streams the current pass found readable, so the share always
    /// leaves room for the other readable stream in the same pass.
    fn admit(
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
    fn discard(&mut self, buffer: &mut [u8; RESIDENT_OUTPUT_BYTES]) -> bool {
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
