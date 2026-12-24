//! Waiting for one child's exit on a process descriptor, bounded by the command's deadline.
//!
//! A pidfd becomes readable when its process exits, so a `poll` on it returns at the exit itself
//! rather than at the next step of a sleep schedule. The schedule it replaces checked again
//! after 50 microseconds and doubled up to 5 milliseconds, so a command that exited at 4 ms was
//! noticed at about 6.35 ms, and later still when the sleeps overshot on a busy machine (issue
//! #128).
//!
//! The same descriptor is what lets the output loop see the exit while a pipe is still open
//! (see [`super::pipes`]).

use std::os::fd::OwnedFd;
use std::process::Child;
use std::time::Instant;

use crate::{pid1, pidfd};

/// How one watched wait ended.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Watched {
    /// The child has exited and can be reaped without blocking.
    Exited,
    /// The deadline passed with the child still running.
    Deadline,
    /// The kernel would not watch the child, so the caller must wait some other way.
    Unwatchable,
}

/// Opens a process descriptor for the child, or `None` when the kernel refuses one.
///
/// The child has not been reaped, so its process identifier cannot have been reused and the
/// descriptor names exactly this child.
pub(super) fn open(child: &Child) -> Option<OwnedFd> {
    pidfd::open(child.id())
}

/// Waits until the child behind `descriptor` exits or `until` passes.
pub(super) fn watch(descriptor: Option<&OwnedFd>, until: Instant) -> Watched {
    let Some(descriptor) = descriptor else {
        return Watched::Unwatchable;
    };
    // A command that closed its output and runs on is waited for here, possibly for a long
    // time, so the wait is taken in slices with the periodic reap between them.
    loop {
        let slice = until.min(Instant::now() + pid1::REAP_INTERVAL);
        if pidfd::exited(descriptor, slice) {
            return Watched::Exited;
        }
        if slice >= until {
            return Watched::Deadline;
        }
        pid1::reap_due();
    }
}
