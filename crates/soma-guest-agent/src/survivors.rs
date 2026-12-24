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
//! belongs to (see [`Pass`]). A process the command started on purpose to outlive it (the live
//! browser is the first) is still named in [`SURVIVORS_FILE`] and spared. Shutdown and the
//! pre-capture sweep call [`crate::descendants::sweep_strays`] and spare nothing.

#![allow(unsafe_code)]

use std::collections::BTreeSet;
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

use crate::contained_read;
use crate::descendants;
use crate::held;
use crate::pid1;
use crate::processes::{self, Process};

use strays::{Expired, Pass};

const INIT_PID: i32 = 1;
/// Where a command names the processes that are meant to outlive it, one decimal id per line.
///
/// An id matches a process when it is that process's id, its process group, or its session, so
/// naming the leader of a `setsid` session spares everything the leader started. The file lives
/// in `/run`, which every Instance gets as a fresh tmpfs, so a restored clone never inherits a
/// survivor list from the machine that was captured.
pub const SURVIVORS_FILE: &str = "/run/soma/survivors";
/// The most bytes of the survivor list the agent will read; a longer list spares nothing, as an
/// unreadable one does.
const MAX_SURVIVORS_BYTES: u64 = 1024 * 1024;
const SWEEP_POLL: Duration = Duration::from_millis(1);

/// As PID 1, kills what a command that began at `since` left running outside its process group,
/// except the survivors named in `survivors`, and reaps until those are gone or `until` passes.
///
/// `since` is [`processes::ticks_since_boot`] read before the command was spawned. The process
/// table is read again after every pass that killed a stray or found a listed process gone, so
/// the child of one that forked while it was being killed, or forked and exited before it was
/// read, is caught by the next one. The caller's bound ends a pass as well as the wait between two: the guest
/// makes the table as long as it likes, so each stray is killed as it is found, and one the
/// bound came before is left running.
/// The reap never blocks: every process this sweep spares is still a child of init.
///
/// Outside PID 1 this is a no-op so host tests never signal unrelated processes.
pub fn sweep_command_strays(survivors: &str, since: u64, until: Instant) -> usize {
    if !pid1::is_pid1() {
        return 0;
    }
    sweep(
        survivors,
        since,
        until,
        descendants::other_pids_unless,
        &processes::row,
    )
}

/// The sweep itself, over the processes `listing` names on every pass, each read with `row`.
/// The listing is `None` when the bound it is given passes first.
///
/// Whoever calls this must be entitled to signal every process `row` can read and to collect
/// every child of this process; init is, over the whole guest.
fn sweep(
    survivors: &str,
    since: u64,
    until: Instant,
    listing: impl Fn(&dyn Fn() -> bool) -> Option<Vec<i32>>,
    row: &dyn Fn(i32) -> Option<Process>,
) -> usize {
    let text = contained_read::regular(Path::new(survivors), MAX_SURVIVORS_BYTES)
        .ok()
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        .unwrap_or_default();
    let ids = survivor_ids(&text);
    let cgroups = spared_cgroups(&text);
    // The agent opens a terminal only between commands and lets go of a command before its sweep,
    // so a shell that is held here is older than the command, also when both started in one tick
    // and the times alone would not say so. That spares what belongs to the shell as well.
    let shells = held::held();
    let row = &|pid| {
        row(pid).map(|process| Process {
            started: if shells.contains(&pid) {
                0
            } else {
                process.started
            },
            ..process
        })
    };
    let expired = || Instant::now() >= until;
    let mut reaped = 0;
    // Listed processes without a row: gone since the listing, or kernel threads. Each asks for
    // one more pass and not for one every time, because a kernel thread never gets a row.
    let mut absent = BTreeSet::new();
    loop {
        let mut again = false;
        let mut pass = Pass::new(since, &ids, row, &expired);
        for pid in listing(&expired).unwrap_or_default() {
            match pass.is_stray(pid) {
                Ok(true) => {}
                Ok(false) => {
                    again |= pass.is_absent(pid) && absent.insert(pid);
                    continue;
                }
                Err(Expired) => break,
            }
            if !cgroups.is_empty()
                && processes::text(&format!("/proc/{pid}/cgroup"))
                    .is_ok_and(|contents| cgroup_spared(&cgroups, &contents))
            {
                continue;
            }
            // SAFETY: `kill` with a positive identifier has no memory preconditions; a stray
            // has a row, and `row` reads neither this process nor init (see `processes::row`).
            unsafe { libc::kill(pid, libc::SIGKILL) };
            again = true;
        }
        reaped += held::reap_others();
        if !again || expired() {
            return reaped;
        }
        thread::sleep(SWEEP_POLL);
    }
}

/// Parses the survivor list: one positive decimal id per line, anything else ignored.
///
/// Ids at or below init are dropped, so a list can never name init or exempt "everything".
#[must_use]
pub fn survivor_ids(text: &str) -> BTreeSet<i32> {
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
                .filter_map(|root| path.strip_prefix(root.as_str()))
                .any(|rest| rest.is_empty() || rest.starts_with('/'))
        })
}

mod strays;

#[cfg(test)]
mod tests;
