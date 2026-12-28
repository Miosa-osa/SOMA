//! Process-group termination and complete descendant reaping.
//!
//! A command runs in its own process group so one signal reaches every member.
//! As PID 1 the agent additionally sweeps every other process in the guest at shutdown and
//! before a capture, so nothing survives either.
//! A command that ran over is swept more narrowly, by [`crate::survivors`].
//! No wait here is unbounded: a killed process that will not leave costs a budget, never init.

#![allow(unsafe_code)]

use std::fs;
use std::io;
use std::thread;
use std::time::{Duration, Instant};

use crate::pid1;

const INIT_PID: i32 = 1;
/// Longest a full sweep waits for the processes it killed to leave the process table.
///
/// `SIGKILL` cannot be refused, so this is not a grace for the processes; it is the ceiling on
/// how long init waits for the kernel to finish tearing them down. It sits well inside
/// [`soma_guest::FLUSH_BUDGET`], which the host allows a shutdown it asks for, and inside the
/// five seconds it allows one whose owner is gone, so the flush still gets its time when a
/// process is stuck somewhere no signal reaches.
pub const SWEEP_BUDGET: Duration = Duration::from_secs(2);
/// First and longest pause between two looks at whether killed processes have gone.
///
/// A killed process is usually reapable within microseconds, so the first look comes that soon
/// and the pauses double from there up to the ceiling.
const FIRST_PAUSE: Duration = Duration::from_micros(50);
const LONGEST_PAUSE: Duration = Duration::from_millis(1);

/// Sends `SIGKILL` to every member of the process group.
///
/// Group identifiers at or below the init process are never signalled.
pub fn kill_group(pgid: i32) {
    if pgid <= INIT_PID {
        return;
    }
    // SAFETY: `kill` with a negative process-group identifier above one has no memory
    // preconditions and can only reach processes in that group.
    unsafe { libc::kill(-pgid, libc::SIGKILL) };
}

/// Sends `SIGHUP` to every member of the process group.
///
/// Ordinary background jobs left in the group terminate on `SIGHUP`, while a daemon started with
/// `nohup` ignores `SIGHUP` and survives after its command exits cleanly with closed pipes.
/// Group identifiers at or below the init process are never signalled.
pub fn hangup_group(pgid: i32) {
    if pgid <= INIT_PID {
        return;
    }
    // SAFETY: `kill` with a negative process-group identifier above one has no memory
    // preconditions and can only reach processes in that group.
    unsafe { libc::kill(-pgid, libc::SIGHUP) };
}

/// Reaps the children in the process group until none is left or `until` passes, and returns
/// the count.
///
/// Callers must kill the group first. The wait is bounded all the same, because a killed process
/// can take arbitrarily long to leave (a large address space to tear down, a thread stuck in the
/// kernel) and every caller has an answer to deliver meanwhile. What is not reaped here is
/// collected by the next [`pid1::reap_orphans`].
pub fn reap_group(pgid: i32, until: Instant) -> usize {
    if pgid <= INIT_PID {
        return 0;
    }
    reap(-pgid, until, || {})
}

/// Waits until nothing is left in the process group or `until` passes, collecting what exits.
///
/// A process started with `setsid` is in the group until it has run that far, and its command can
/// be over first. Killing the group at once would take the process that was about to leave it.
pub fn await_leavers(pgid: i32, until: Instant) {
    if pgid <= INIT_PID {
        return;
    }
    let mut pause = FIRST_PAUSE;
    loop {
        reap(-pgid, Instant::now(), || {});
        // SAFETY: signal zero performs only a permission and existence check.
        let empty = unsafe { libc::kill(-pgid, 0) } != 0;
        if empty || Instant::now() >= until {
            return;
        }
        thread::sleep(pause);
        pause = pause.saturating_mul(2).min(LONGEST_PAUSE);
    }
}

/// As PID 1, kills every other process in the guest and reaps all of them.
///
/// `kill(-1)` signals every process but init in one step under the kernel's task-list lock, so
/// a process that keeps forking cannot slip a successor past it the way it could past a list
/// read from `/proc`. The signal is repeated on every pass regardless, and the reap is bounded
/// by [`SWEEP_BUDGET`], so nothing a workload does can hold init here.
///
/// Outside PID 1 this is a no-op so host tests never signal unrelated processes.
pub fn sweep_strays() -> usize {
    if !pid1::is_pid1() {
        return 0;
    }
    reap(-1, Instant::now() + SWEEP_BUDGET, || {
        // SAFETY: `kill(-1, ...)` has no memory preconditions; it is reached only as the guest's
        // init, where it signals every process of this machine except init itself.
        unsafe { libc::kill(-1, libc::SIGKILL) };
    })
}

/// Reaps the children `selector` names (as `waitpid` reads it) until none is left or `until`
/// passes, running `before_each_pass` ahead of every look.
fn reap(selector: libc::pid_t, until: Instant, mut before_each_pass: impl FnMut()) -> usize {
    let mut reaped = 0;
    let mut pause = FIRST_PAUSE;
    loop {
        before_each_pass();
        loop {
            let mut status = 0;
            // SAFETY: `waitpid` writes one integer into the valid local and, with `WNOHANG`,
            // returns at once; the selector is a group above one or every child of this process.
            let child = unsafe { libc::waitpid(selector, &raw mut status, libc::WNOHANG) };
            if child > 0 {
                reaped += 1;
            } else if child == 0 {
                // Children remain and none has exited yet.
                break;
            } else if io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
                // No child is left to wait for.
                return reaped;
            }
        }
        if Instant::now() >= until {
            return reaped;
        }
        thread::sleep(pause);
        pause = pause.saturating_mul(2).min(LONGEST_PAUSE);
    }
}

/// Lists every process identifier in `/proc` other than this process and init.
#[must_use]
pub fn other_pids() -> Vec<i32> {
    other_pids_unless(&|| false).unwrap_or_default()
}

/// As [`other_pids`], for a caller with a time bound: `expired` is asked before each entry of
/// the listing, which is as long as the guest makes it, and the first true answer ends the
/// listing with `None`.
#[must_use]
pub fn other_pids_unless(expired: &dyn Fn() -> bool) -> Option<Vec<i32>> {
    let own = i32::try_from(std::process::id()).unwrap_or(INIT_PID);
    let Ok(entries) = fs::read_dir("/proc") else {
        return Some(Vec::new());
    };
    let mut pids = Vec::new();
    for entry in entries.filter_map(Result::ok) {
        if expired() {
            return None;
        }
        let pid = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse().ok());
        pids.extend(pid.filter(|pid: &i32| *pid > INIT_PID && *pid != own));
    }
    Some(pids)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reserved_group_identifiers_are_never_signalled_or_awaited() {
        kill_group(0);
        kill_group(1);
        kill_group(-5);
        hangup_group(0);
        hangup_group(1);
        hangup_group(-5);
        assert_eq!(reap_group(0, Instant::now()), 0);
        assert_eq!(reap_group(1, Instant::now()), 0);
    }

    #[test]
    fn stray_sweeps_are_inert_outside_pid_one() {
        assert_eq!(sweep_strays(), 0);
    }

    #[test]
    fn other_pids_excludes_this_process_and_init() {
        let own = i32::try_from(std::process::id()).expect("pid fits");
        let pids = other_pids();
        assert!(!pids.contains(&own));
        assert!(!pids.contains(&1));
    }
}
