//! The guest's process table as `/proc` reports it: who a process is, who it belongs to, and
//! when it was started.
//!
//! Three decisions read it. The sweep that ends a timed-out command has to tell what that
//! command started from what was already running, a closing terminal has to find every job of
//! its session, and neither may count a kernel thread, which no signal ends.

#![allow(unsafe_code)]

use std::fs;

use crate::descendants::other_pids;

/// `PF_KTHREAD` in the flags word of `/proc/<pid>/stat`.
const KERNEL_THREAD: u64 = 0x0020_0000;

/// One row of the process table.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Process {
    /// The process identifier.
    pub pid: i32,
    /// The parent's identifier, which is init's once the real parent has gone.
    pub parent: i32,
    /// The process group identifier.
    pub group: i32,
    /// The session identifier.
    pub session: i32,
    /// When the process was started, in clock ticks since boot (see [`ticks_since_boot`]).
    pub started: u64,
    /// Whether the process has exited and only waits to be reaped.
    pub zombie: bool,
}

/// Reads one `/proc/<pid>/stat` line; `None` for a kernel thread or a line that is not one.
///
/// The command name sits in parentheses and may itself contain spaces and parentheses, so the
/// fields are counted from the last closing parenthesis. A kernel thread is never returned: it
/// ignores `SIGKILL` and never exits, so a sweep that waited on one spent its whole budget
/// (SOMA#159).
#[must_use]
pub fn parse(pid: i32, stat: &str) -> Option<Process> {
    let rest = &stat[stat.rfind(')')? + 1..];
    // After the name: state, parent, group, session, then (counting the state as field 0) the
    // flags at 6 and the start time at 19.
    let fields: Vec<&str> = rest.split_whitespace().take(20).collect();
    let number = |index: usize| fields.get(index)?.parse::<u64>().ok();
    let identifier = |index: usize| fields.get(index)?.parse::<i32>().ok();
    if number(6)? & KERNEL_THREAD != 0 {
        return None;
    }
    Some(Process {
        pid,
        parent: identifier(1)?,
        group: identifier(2)?,
        session: identifier(3)?,
        started: number(19)?,
        zombie: *fields.first()? == "Z",
    })
}

/// Every process in the guest other than this one, init, and the kernel's own threads.
#[must_use]
pub fn table() -> Vec<Process> {
    other_pids().into_iter().filter_map(row).collect()
}

/// The row [`table`] holds for `pid`; `None` for a process that has gone, for this one, for
/// init, and for a kernel thread.
#[must_use]
pub fn row(pid: i32) -> Option<Process> {
    if pid <= 1 || u32::try_from(pid) == Ok(std::process::id()) {
        return None;
    }
    parse(pid, &fs::read_to_string(format!("/proc/{pid}/stat")).ok()?)
}

/// The current time on the clock and in the unit `/proc/<pid>/stat` states start times in.
///
/// A process started after this call reports a start time at or above the value returned, and
/// one started a whole tick or more before it reports less. A tick is 10 ms, so a process
/// started within the same tick, just before the call, cannot be told from one started after.
#[must_use]
pub fn ticks_since_boot() -> u64 {
    let mut now = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `clock_gettime` writes one `timespec` through the pointer to the live local.
    if unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &raw mut now) } != 0 {
        return u64::MAX;
    }
    // SAFETY: `sysconf` takes one integer name and reads no memory of this process.
    let per_second = u64::try_from(unsafe { libc::sysconf(libc::_SC_CLK_TCK) }).unwrap_or(100);
    let seconds = u64::try_from(now.tv_sec).unwrap_or(0);
    let nanoseconds = u64::try_from(now.tv_nsec).unwrap_or(0);
    seconds
        .saturating_mul(per_second)
        .saturating_add(nanoseconds.saturating_mul(per_second) / 1_000_000_000)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_row_is_read_from_after_the_last_parenthesis_and_kernel_threads_are_not_rows() {
        let stat = "412 (node (v22) x) S 7 430 412 0 -1 4194560 0 0 0 0 0 0 0 0 20 0 1 0 9911 0";
        assert_eq!(
            parse(412, stat),
            Some(Process {
                pid: 412,
                parent: 7,
                group: 430,
                session: 412,
                started: 9911,
                zombie: false,
            })
        );
        let zombie = "77 (sleep) Z 1 77 77 0 -1 4194560 0 0 0 0 0 0 0 0 20 0 1 0 9 0 0";
        assert!(parse(77, zombie).is_some_and(|process| process.zombie));
        let kthread = "2 (kthreadd) S 0 0 0 0 -1 2129984 0 0 0 0 0 0 0 0 20 0 1 0 1 0 0";
        assert_eq!(parse(2, kthread), None);
        assert_eq!(parse(9, "9 (short) S 1"), None);
        assert_eq!(parse(9, "garbage"), None);
    }

    #[test]
    fn a_process_started_after_a_reading_of_the_clock_reports_a_start_at_or_after_it() {
        // The command sweep rests on this: the kernel's start times and this clock agree.
        let own = i32::try_from(std::process::id()).expect("pid");
        let stat = fs::read_to_string("/proc/self/stat").expect("own stat");
        let this = parse(own, &stat).expect("own row");
        let before = ticks_since_boot();
        let mut child = std::process::Command::new("/bin/sleep")
            .arg("30")
            .spawn()
            .expect("a child");
        let pid = i32::try_from(child.id()).expect("pid");
        let stat = fs::read_to_string(format!("/proc/{pid}/stat")).expect("child stat");
        let row = parse(pid, &stat).expect("child row");
        let after = ticks_since_boot();
        child.kill().expect("kill");
        child.wait().expect("reap");

        assert!(this.started <= before, "{this:?} is older than {before}");
        assert!(before <= row.started && row.started <= after, "{row:?}");
        assert_eq!(row.parent, own);
    }
}
