//! Whether anything left in a command's process group can still write to its output.
//!
//! A command's own process exiting does not end its output: `sh -c 'worker & echo started'`
//! leaves `worker` in the command's group with the command's pipes, and what it writes belongs
//! to the command as much as what the shell wrote. The output loop therefore asks this before
//! it stops reading for a command whose own process has gone.
//!
//! Only the group counts. A process the command moved out of it (`setsid`, a container engine)
//! is a daemon started to outlive the command, and one that stayed in the group but gave the
//! pipes up (`server >log 2>&1 &`) has nothing more to say here. Neither is waited for.
//!
//! The group's processes are hostile input, so nothing here follows one of their descriptors.
//! A descriptor is told from its `/proc` link text alone, which the kernel writes without
//! asking the file system the descriptor refers to; a `stat` through the link would ask it, and
//! a guest process serving that file system could leave the agent waiting for an answer.
//!
//! `/proc` is not read in one step, so "nobody holds a pipe" is only believed from a pass in
//! which no member was seen to go (see [`held`]).
//!
//! The table is as large as the guest makes it, and a member can have as many threads and
//! descriptors as its limits allow, so a reading has a time bound of its own: the caller's,
//! which is the last moment any drain of the command may run to. The bound is asked about
//! before every entry of every listing (a process, a thread, a descriptor), so a reading that
//! reaches it starts nothing more and answers "still held", which at that moment ends the
//! command as a timeout. Past the bound runs the read under way and that entry's set lookups.

use std::collections::BTreeSet;
use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::MetadataExt as _;
use std::path::Path;
use std::time::Instant;

use crate::descendants;
use crate::processes;

/// Whether a reading's time is up.
type Clock<'a> = &'a dyn Fn() -> bool;

/// Most passes one answer reads the process table for.
///
/// A pass is repeated only when a process went while it ran. A process that goes before its
/// group can be read counts too, whatever group it was in, so a busy guest repeats passes for
/// processes that have nothing to do with the command; this many in a row is then unlikely. A
/// table that loses a process in every one of them is answered as still holding, and asked
/// about again a drain later. So is a group that gains a member in every one of them: a
/// background loop that keeps starting short processes inside the command's group keeps the
/// command open to its deadline even when it gave the pipes up.
const PASSES: usize = 8;

/// One process as a pass first sees it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Row {
    /// In another group, or a kernel thread.
    Outside,
    /// Listed, and gone before its group could be read.
    Gone,
    /// In the command's group, running or not.
    Member,
}

/// What a member of the group has of the command's pipes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Holding {
    /// A running thread of it has one open.
    Held,
    /// It is running and has none.
    Free,
    /// It has no running thread left, or lost its last while it was looked at.
    Gone,
}

/// The process table as one pass reads it.
trait Table {
    /// Every other process, or `None` when the reading's bound cut the listing short.
    fn pids(&self) -> Option<Vec<i32>>;
    fn row(&self, pid: i32, group: i32) -> Row;
    fn holding(&self, pid: i32) -> Holding;
}

/// The pipes one command's output arrives on, by the text `/proc` gives a descriptor of one.
///
/// Both ends of a pipe are one inode of the kernel's one pipe file system, and a descriptor of
/// either reads `pipe:[<inode>]` there. No path can read the same: a path starts with `/`.
pub(super) struct Pipes(Vec<String>);

impl Pipes {
    /// Records the pipes behind the reading ends the caller holds.
    pub(super) fn of<'a>(ends: impl IntoIterator<Item = &'a fs::File>) -> Self {
        Self(
            ends.into_iter()
                // The caller's own descriptor of a pipe it created: nothing a guest serves.
                .filter_map(|end| end.metadata().ok())
                .map(|metadata| format!("pipe:[{}]", metadata.ino()))
                .collect(),
        )
    }

    /// Whether a running member of `process_group` still holds one of these pipes.
    ///
    /// The caller has seen the group's leader exit. The process table is read at most
    /// [`PASSES`] times per call, so the caller asks at most once per drain interval and never
    /// per chunk. No read starts at or after `until`: the answer is then `true`, unproven.
    pub(super) fn held_in(&self, process_group: i32, until: Instant) -> bool {
        let expired = || Instant::now() >= until;
        let reading = Reading {
            pipes: self,
            expired: &expired,
        };
        held(process_group, &reading, &expired)
    }

    /// Whether any descriptor listed in `directory` is one of these pipes; `None` when the
    /// listing could not be read to its end. A listing not yet read to its end when the
    /// reading has `expired` counts as holding one.
    fn listed_in(&self, directory: &Path, expired: &dyn Fn() -> bool) -> Option<bool> {
        if expired() {
            return Some(true);
        }
        for entry in fs::read_dir(directory).ok()? {
            if expired() {
                return Some(true);
            }
            // A descriptor closed since it was listed has no link left and holds nothing.
            let Ok(link) = fs::read_link(entry.ok()?.path()) else {
                continue;
            };
            if self.0.iter().any(|pipe| link.as_os_str() == pipe.as_str()) {
                return Some(true);
            }
        }
        Some(false)
    }
}

/// Whether the group of a leader that has exited still holds a pipe.
///
/// A member that goes while a pass runs may have handed its pipe to a child born after the pass
/// listed the table (a parent that forks and exits is how most servers start), so such a pass
/// proves nothing and the table is read again. A member is then only counted as having gone
/// during the pass if no earlier pass already saw it gone: a zombie nobody collects stays in
/// the table, and whatever it started is in every later listing. The leader starts out that
/// way, because the caller saw it exit before asking.
///
/// A running member can also hand its pipe on without going: it forks a holder after the
/// listing and closes its own copy before it is looked at. So a pass that found nothing is
/// believed only if a second listing shows no member the first did not. What is left unseen is
/// such a child that itself forked and went before that second listing, twice over inside one
/// pass; closing that needs the group stopped while it is read.
///
/// `expired` is asked before every row, member and listing. Once it answers true no read
/// starts, and the reading, which has then proven nothing, answers as held.
fn held(group: i32, table: &impl Table, expired: &dyn Fn() -> bool) -> bool {
    let mut seen_gone = BTreeSet::from([group]);
    for _ in 0..PASSES {
        if expired() {
            return true;
        }
        let Some(listed) = table.pids() else {
            return true;
        };
        // Every group is read before any descriptor, so the listing is as fresh as can be when
        // a member is found gone. `known` lets `joined` find a pid without walking the listing.
        let mut rows = Vec::with_capacity(listed.len());
        let mut known = BTreeSet::new();
        for pid in &listed {
            if expired() {
                return true;
            }
            known.insert(*pid);
            rows.push(table.row(*pid, group));
        }
        let mut settled = true;
        for (pid, row) in listed.iter().zip(rows) {
            if expired() {
                return true;
            }
            let holding = match row {
                Row::Outside => continue,
                Row::Gone => Holding::Gone,
                Row::Member => table.holding(*pid),
            };
            match holding {
                Holding::Held => return true,
                Holding::Free => {}
                // Seen gone for the first time in this pass, or already by an earlier one.
                Holding::Gone => settled &= !seen_gone.insert(*pid),
            }
        }
        if settled && !joined(group, &known, table, expired) {
            return false;
        }
    }
    // Stopping now would drop output on a guess. The command's deadline bounds the wait.
    true
}

/// Whether the group has a member now that `listed` does not name, or the reading `expired`
/// before this second listing could show that it has none.
fn joined(group: i32, listed: &BTreeSet<i32>, table: &impl Table, expired: Clock<'_>) -> bool {
    let new = |pid| expired() || (!listed.contains(&pid) && table.row(pid, group) == Row::Member);
    table.pids().is_none_or(|now| now.into_iter().any(new))
}

/// One reading of the guest's process table for a command's pipes, until it has `expired`.
struct Reading<'a> {
    pipes: &'a Pipes,
    expired: &'a dyn Fn() -> bool,
}

impl Table for Reading<'_> {
    fn pids(&self) -> Option<Vec<i32>> {
        descendants::other_pids_unless(self.expired)
    }

    fn row(&self, pid: i32, group: i32) -> Row {
        let Ok(stat) = fs::read_to_string(format!("/proc/{pid}/stat")) else {
            return Row::Gone;
        };
        match processes::parse(pid, &stat) {
            Some(process) if process.group == group => Row::Member,
            _ => Row::Outside,
        }
    }

    fn holding(&self, pid: i32) -> Holding {
        // A thread listing the time ran out on has proven nothing, here and below.
        let Some(threads) = running_threads(pid, self.expired) else {
            return Holding::Held;
        };
        // The descriptors of a process are read through its first thread. When that thread
        // has exited and others run on, the process row reads as a zombie and that listing is
        // empty, so each running thread is asked instead.
        let first = [pid];
        let asked: &[i32] = if threads.contains(&pid) {
            &first
        } else {
            &threads
        };
        let mut complete = !asked.is_empty();
        for thread in asked {
            let listing = format!("/proc/{pid}/task/{thread}/fd");
            match self.pipes.listed_in(Path::new(&listing), self.expired) {
                Some(true) => return Holding::Held,
                Some(false) => {}
                None if denied(&listing) => return Holding::Held,
                None => complete = false,
            }
        }
        // A listing is only the whole of a process's descriptors if the process was still
        // running when it ended: the listing of one that is exiting just stops.
        match complete.then(|| running_threads(pid, self.expired)) {
            Some(None) => Holding::Held,
            Some(Some(still)) if !still.is_empty() => Holding::Free,
            _ => Holding::Gone,
        }
    }
}

/// Whether the listing exists and this process may not read it.
///
/// A running member whose descriptors cannot be listed is taken to hold the pipes: the
/// command's deadline bounds the wait, and stopping would drop output on a guess.
fn denied(listing: &str) -> bool {
    fs::read_dir(listing).is_err_and(|error| error.kind() == ErrorKind::PermissionDenied)
}

/// The threads of `pid` that have not exited; empty when the process has gone or only waits to
/// be collected, and `None` when the reading `expired` with threads still to look at.
fn running_threads(pid: i32, expired: &dyn Fn() -> bool) -> Option<Vec<i32>> {
    let Ok(entries) = fs::read_dir(format!("/proc/{pid}/task")) else {
        return Some(Vec::new());
    };
    let mut running = Vec::new();
    for entry in entries.filter_map(Result::ok) {
        if expired() {
            return None;
        }
        let Some(thread) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse().ok())
        else {
            continue;
        };
        if fs::read_to_string(format!("/proc/{pid}/task/{thread}/stat"))
            .ok()
            .and_then(|stat| processes::parse(thread, &stat))
            .is_some_and(|row| !row.zombie)
        {
            running.push(thread);
        }
    }
    Some(running)
}

#[cfg(test)]
mod tests;
