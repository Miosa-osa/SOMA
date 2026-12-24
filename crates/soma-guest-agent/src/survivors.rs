//! What the end of a command that ran over is allowed to kill.
//!
//! A command that ends normally takes only its own process group with it, so a daemon it
//! started on purpose (`setsid`, `nohup`) stays. A command that hit its deadline, overflowed its
//! output, or lost its sink is different: whatever it moved out of its group is still running the
//! work that was just refused, so the agent sweeps for it.
//!
//! "Hit its deadline" includes a command whose own process exited, even with status zero, while
//! a member of its process group kept an output pipe open until the deadline. Such a command is
//! reported as timed out and swept like any other, so a daemon it detached correctly is ended
//! too unless it is named in [`SURVIVORS_FILE`] or lives in a spared cgroup.
//!
//! That sweep once killed every process in the guest, which took the caller's terminal and
//! every daemon an earlier command had started along with the one command at fault. It now ends
//! only what the command itself started, told apart by when a process was born and whom it
//! belongs to (see [`strays`]). A process the command started on purpose to outlive it (the live
//! browser is the first) is still named in [`SURVIVORS_FILE`] and spared. Shutdown and the
//! pre-capture sweep call [`crate::descendants::sweep_strays`] and spare nothing.

#![allow(unsafe_code)]

use std::fs;
use std::thread;
use std::time::{Duration, Instant};

use crate::held;
use crate::pid1;
use crate::processes::{self, Process};

const INIT_PID: i32 = 1;
/// Where a command names the processes that are meant to outlive it, one decimal id per line.
///
/// An id matches a process when it is that process's id, its process group, or its session, so
/// naming the leader of a `setsid` session spares everything the leader started. The file lives
/// in `/run`, which every Instance gets as a fresh tmpfs, so a restored clone never inherits a
/// survivor list from the machine that was captured.
pub const SURVIVORS_FILE: &str = "/run/soma/survivors";
const SWEEP_POLL: Duration = Duration::from_millis(1);

/// As PID 1, kills what a command that began at `since` left running outside its process group,
/// except the survivors named in `survivors`, and reaps until those are gone or `until` passes.
///
/// `since` is [`processes::ticks_since_boot`] read before the command was spawned. The process
/// table is read again on every pass, so a stray that forks while it is being killed is caught
/// by the next one, and the caller's bound is what ends a wait for a process that will not go.
/// The reap never blocks: every process this sweep spares is still a child of init.
///
/// Outside PID 1 this is a no-op so host tests never signal unrelated processes.
pub fn sweep_command_strays(survivors: &str, since: u64, until: Instant) -> usize {
    if !pid1::is_pid1() {
        return 0;
    }
    sweep(survivors, since, until, processes::table)
}

/// The sweep itself, over the process table `table` reads on every pass.
///
/// Whoever calls this must be entitled to signal every row that table can hold and to collect
/// every child of this process; init is, over the whole guest.
fn sweep(survivors: &str, since: u64, until: Instant, table: impl Fn() -> Vec<Process>) -> usize {
    let text = fs::read_to_string(survivors).unwrap_or_default();
    let ids = survivor_ids(&text);
    let cgroups = spared_cgroups(&text);
    let mut reaped = 0;
    loop {
        let targets: Vec<i32> = strays(since, &ids, &table())
            .into_iter()
            .filter(|pid| {
                cgroups.is_empty()
                    || !fs::read_to_string(format!("/proc/{pid}/cgroup"))
                        .is_ok_and(|contents| cgroup_spared(&cgroups, &contents))
            })
            .collect();
        for pid in &targets {
            // SAFETY: `kill` with a positive identifier has no memory preconditions; the
            // identifier was read from the process table, which holds neither this process nor
            // init (see `processes::table`).
            unsafe { libc::kill(*pid, libc::SIGKILL) };
        }
        reaped += held::reap_others();
        if targets.is_empty() || Instant::now() >= until {
            return reaped;
        }
        thread::sleep(SWEEP_POLL);
    }
}

/// Parses the survivor list: one positive decimal id per line, anything else ignored.
///
/// Ids at or below init are dropped, so a list can never name init or exempt "everything".
#[must_use]
pub fn survivor_ids(text: &str) -> Vec<i32> {
    text.lines()
        .filter_map(|line| line.trim().parse::<i32>().ok())
        .filter(|id| *id > INIT_PID)
        .collect()
}

/// The cgroups a survivor list spares, from lines of the form `cgroup:/path`.
///
/// A process is spared when its cgroup is the named one or lies beneath it, which is how a
/// container engine survives the sweep that ends a command: the engine, its supervisor, every
/// shim, and every container process share two subtrees, and none of them can be named by process
/// id, group, or session, because containers start their own sessions. The root cgroup is never
/// accepted, so a list cannot exempt everything.
#[must_use]
pub fn spared_cgroups(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|line| line.trim().strip_prefix("cgroup:"))
        .map(|path| path.trim().trim_end_matches('/').to_owned())
        .filter(|path| path.starts_with('/') && path.len() > 1 && !path.contains(".."))
        .collect()
}

/// Whether the contents of `/proc/<pid>/cgroup` place the process in or under a spared cgroup.
#[must_use]
pub fn cgroup_spared(spared: &[String], proc_cgroup: &str) -> bool {
    // On cgroup v2 the file is the single line `0::/path`.
    proc_cgroup
        .lines()
        .filter_map(|line| line.strip_prefix("0::"))
        .any(|path| {
            spared
                .iter()
                .any(|root| path == root || path.starts_with(&format!("{root}/")))
        })
}

/// The processes the end of a command that began at `since` must kill.
///
/// A process is the command's when it was started at or after `since` and nothing ties it to
/// work that was already running. Three things do, and each spares it:
///
/// - a parent, at any remove, that is older than the command and is not init: the process is a
///   child of a daemon or of the terminal's shell, which went on working while the command ran;
/// - a process group or session led by a live process older than the command: the same, for a
///   child whose parent has since exited, since a process keeps both across being orphaned;
/// - the survivor list naming its id, its group, or its session.
///
/// What is left started during the command and belongs to nothing older: the command's own
/// group, and whatever it moved into a group or session of its own. The one thing this cannot
/// tell apart is an orphan that an older daemon started in a brand-new session while the command
/// ran; a daemon that does so names its cgroup in the survivor list, as the container engine
/// does.
#[must_use]
pub fn strays(since: u64, survivors: &[i32], table: &[Process]) -> Vec<i32> {
    let row = |pid: i32| table.iter().find(|process| process.pid == pid);
    let older = |pid: i32| pid > INIT_PID && row(pid).is_some_and(|leader| leader.started < since);
    let descends_from_older = |process: &Process| {
        let mut parent = process.parent;
        // The table is finite and a parent chain has no cycle, so its length bounds the walk.
        for _ in 0..table.len() {
            match row(parent) {
                Some(ancestor) if ancestor.started < since => return true,
                Some(ancestor) => parent = ancestor.parent,
                None => return false,
            }
        }
        false
    };
    table
        .iter()
        .filter(|process| process.started >= since)
        .filter(|process| {
            ![process.pid, process.group, process.session]
                .iter()
                .any(|id| survivors.contains(id))
        })
        .filter(|process| !older(process.group) && !older(process.session))
        .filter(|process| !descends_from_older(process))
        .map(|process| process.pid)
        .collect()
}

#[cfg(test)]
mod tests;
