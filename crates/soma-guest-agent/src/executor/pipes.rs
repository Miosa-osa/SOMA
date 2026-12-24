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
//!
//! The moment the group is found to hold no pipe, the pipes are counted once more and that
//! count is owed in the same way. No member can write after it, so whatever any member wrote,
//! at any time before it let go, is delivered before the command ends, however slow the sink
//! and however the last write and the last check fell. Bytes still unread at the deadline make
//! the command a timeout, never a clean exit with output missing.
//!
//! That count is of the whole pipe, and a pipe does not say who wrote a byte. A holder outside
//! the group that wrote during the [`EXIT_DRAIN`] wait therefore has up to one pipe capacity
//! of its output delivered as well, charged to the allowance and bounded by the deadline like
//! the rest; ADR 0106 records what that can do to the status.

#![allow(unsafe_code)]

use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::process::{ChildStderr, ChildStdout};
use std::time::{Duration, Instant};

use crate::descendants;
use crate::output::OutputBudget;
use crate::pid1;

use super::lapse::{Lapse, lapse};
use super::source::{Source, Stream};
use super::writers::Pipes;
use super::{EXIT_DRAIN, KILL_GRACE, OutputSink, RESIDENT_OUTPUT_BYTES, TIMEOUT_DRAIN};

/// Upper bound on one `poll` wait so a lost wake-up cannot stall the loop.
const POLL_CEILING_MILLIS: libc::c_int = 250;

/// What the bounded loop observed.
pub(super) struct Streamed {
    pub(super) limit_hit: bool,
    pub(super) timed_out: bool,
    pub(super) sink_failed: bool,
    pub(super) stdout_bytes: u64,
    pub(super) stderr_bytes: u64,
    pub(super) kill_by: Instant,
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
    // Whether the group was found to hold no pipe and what it left has been counted as owed.
    let mut let_go = false;
    // No drain, whatever started it, may run later than this: the report has a deadline too.
    let last_drain = deadline + TIMEOUT_DRAIN;
    while !sources.is_empty() {
        // A long command must not keep the guest's exited orphans waiting for its own end.
        pid1::reap_due();
        let timeout = match wait_millis(observed.kill_by) {
            Some(timeout) => timeout,
            None if killed => break,
            None => match lapse(exited, owed(&sources), let_go, deadline, || {
                pipes.held_in(process_group, last_drain)
            }) {
                Lapse::Done => break,
                Lapse::ReadOn => {
                    // Owed bytes are read without waiting, which is only right while they are
                    // in the pipes: whatever another reader took is no longer owed, or this
                    // would poll for it again and again until the deadline.
                    sources.iter_mut().for_each(Source::forgive_taken);
                    if !owed(&sources) {
                        continue;
                    }
                    0
                }
                Lapse::LetGo => {
                    // Counted after the group was found to hold nothing, never before: a
                    // member cannot write once it has no pipe, so every byte the group wrote
                    // is in this count, and a count taken earlier could miss its last write.
                    // Bytes of a holder outside the group are in it too: nothing tells them
                    // apart, and a member that wrote and went leaves no trace to decide by.
                    let_go = true;
                    sources.iter_mut().for_each(Source::count_owed);
                    continue;
                }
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
            sources.iter_mut().for_each(Source::count_owed);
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

pub(super) const fn readable(fd: RawFd) -> libc::pollfd {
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
