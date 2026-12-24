//! Collecting the command's own exit once its output has been dealt with.
//!
//! A child whose pipes closed has usually exited already, and then one reapability check is all
//! the wait costs. Otherwise the exit is seen on a process descriptor the moment it happens; only
//! a kernel that refuses one sends the wait back to the bounded sleep schedule.
//!
//! A child still running at the bound is killed, and that is reported as what it is: the command
//! ran over. The kill itself is not waited on here, because a killed process can take a long time
//! to leave and the caller's reap has one budget for everything that is on its way out.

use std::iter;
use std::os::fd::OwnedFd;
use std::os::unix::process::ExitStatusExt as _;
use std::process::{Child, ExitStatus};
use std::thread;
use std::time::{Duration, Instant};

use crate::descendants;
use crate::output::Ending;
use crate::pid1;

use super::exit::{self, Watched};

/// First wait between reapability checks after the child's pipes reached their end, on the one
/// path that still polls: a kernel that will not give the agent a process descriptor.
///
/// A child that closed its pipes is already inside its own exit and becomes reapable within
/// microseconds, so the first check must not cost more than that; the flat ceiling below would
/// otherwise dominate every short command whenever the parent lost that race.
pub(super) const FIRST_WAIT_POLL: Duration = Duration::from_micros(50);
/// Longest wait between reapability checks, for a child that outlives its own pipes.
pub(super) const WAIT_POLL: Duration = Duration::from_millis(5);
/// The signal the agent ends a command with, as an ending.
const KILLED: Ending = Ending::Signaled(9);

/// How the wait for the command's own process ended.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Waited {
    /// How the process ended, as far as the wait saw.
    pub(super) ending: Ending,
    /// Whether the process was still running at the bound and was killed for it.
    pub(super) overran: bool,
}

/// The waits between reapability checks, in the order the loop takes them.
///
/// The sequence starts at [`FIRST_WAIT_POLL`], doubles, and saturates at [`WAIT_POLL`]; it is
/// endless, so the loop's absolute deadline is what ends the wait.
pub(super) fn waits() -> impl Iterator<Item = Duration> {
    iter::successors(Some(FIRST_WAIT_POLL), |poll| {
        Some(poll.saturating_mul(2).min(WAIT_POLL))
    })
}

/// Waits for the child's exit until `until`, then kills its group.
pub(super) fn for_child(
    child: &mut Child,
    descriptor: Option<&OwnedFd>,
    until: Instant,
    process_group: i32,
) -> Waited {
    match child.try_wait() {
        Ok(Some(status)) => return exited(ending(status)),
        Ok(None) => {}
        Err(_) => return exited(Ending::Unknown),
    }
    match exit::watch(descriptor, until) {
        Watched::Exited => exited(child.wait().map_or(Ending::Unknown, ending)),
        Watched::Deadline => kill(child, process_group),
        Watched::Unwatchable => poll_for_child(child, until, process_group),
    }
}

pub(super) fn poll_for_child(child: &mut Child, until: Instant, process_group: i32) -> Waited {
    let mut waits = waits();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return exited(ending(status)),
            Ok(None) if Instant::now() < until => {
                pid1::reap_due();
                thread::sleep(waits.next().unwrap_or(WAIT_POLL));
            }
            Ok(None) => return kill(child, process_group),
            Err(_) => return exited(Ending::Unknown),
        }
    }
}

const fn exited(ending: Ending) -> Waited {
    Waited {
        ending,
        overran: false,
    }
}

/// Kills the group of a child that ran past the bound and takes its status if it is already
/// there; the caller's bounded reap collects it otherwise.
fn kill(child: &mut Child, process_group: i32) -> Waited {
    descendants::kill_group(process_group);
    Waited {
        ending: child.try_wait().ok().flatten().map_or(KILLED, ending),
        overran: true,
    }
}

fn ending(status: ExitStatus) -> Ending {
    if let Some(code) = status.code() {
        return Ending::Exited(code);
    }
    status
        .signal()
        .and_then(|signal| u8::try_from(signal).ok())
        .map_or(Ending::Unknown, Ending::Signaled)
}
