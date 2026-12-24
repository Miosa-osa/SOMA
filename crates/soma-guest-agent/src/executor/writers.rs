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

use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::MetadataExt as _;
use std::path::Path;

use crate::descendants;
use crate::processes;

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
    fn pids(&self) -> Vec<i32>;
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
    /// per chunk.
    pub(super) fn held_in(&self, process_group: i32) -> bool {
        held(process_group, self)
    }

    /// Whether any descriptor listed in `directory` is one of these pipes; `None` when the
    /// listing could not be read to its end.
    fn listed_in(&self, directory: &Path) -> Option<bool> {
        for entry in fs::read_dir(directory).ok()? {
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
fn held(group: i32, table: &impl Table) -> bool {
    let mut seen_gone = vec![group];
    for _ in 0..PASSES {
        // Every group is read before any descriptor, so the listing is as fresh as it can be
        // when a member is found gone.
        let listed = table.pids();
        let rows: Vec<Row> = listed.iter().map(|pid| table.row(*pid, group)).collect();
        let mut gone = Vec::new();
        for (pid, row) in listed.iter().zip(rows) {
            let holding = match row {
                Row::Outside => continue,
                Row::Gone => Holding::Gone,
                Row::Member => table.holding(*pid),
            };
            match holding {
                Holding::Held => return true,
                Holding::Free => {}
                Holding::Gone => gone.push(*pid),
            }
        }
        let settled = gone.iter().all(|pid| seen_gone.contains(pid));
        seen_gone.append(&mut gone);
        if settled && !joined(group, &listed, table) {
            return false;
        }
    }
    // Stopping now would drop output on a guess. The command's deadline bounds the wait.
    true
}

/// Whether the group has a member now that `listed` does not name.
fn joined(group: i32, listed: &[i32], table: &impl Table) -> bool {
    table
        .pids()
        .into_iter()
        .filter(|pid| !listed.contains(pid))
        .any(|pid| table.row(pid, group) == Row::Member)
}

impl Table for Pipes {
    fn pids(&self) -> Vec<i32> {
        descendants::other_pids()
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
        let threads = running_threads(pid);
        // The descriptors of a process are read through its first thread. When that thread
        // has exited and others run on, the process row reads as a zombie and that listing is
        // empty, so each running thread is asked instead.
        let listings: Vec<String> = if threads.contains(&pid) {
            vec![format!("/proc/{pid}/fd")]
        } else {
            threads
                .iter()
                .map(|thread| format!("/proc/{pid}/task/{thread}/fd"))
                .collect()
        };
        let mut complete = !listings.is_empty();
        for listing in listings {
            match self.listed_in(Path::new(&listing)) {
                Some(true) => return Holding::Held,
                Some(false) => {}
                None if denied(&listing) => return Holding::Held,
                None => complete = false,
            }
        }
        // A listing is only the whole of a process's descriptors if the process was still
        // running when it ended: the listing of one that is exiting just stops.
        if complete && !running_threads(pid).is_empty() {
            Holding::Free
        } else {
            Holding::Gone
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
/// be collected.
fn running_threads(pid: i32) -> Vec<i32> {
    let Ok(entries) = fs::read_dir(format!("/proc/{pid}/task")) else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .filter_map(|entry| entry.file_name().to_str()?.parse::<i32>().ok())
        .filter(|thread| {
            fs::read_to_string(format!("/proc/{pid}/task/{thread}/stat"))
                .ok()
                .and_then(|stat| processes::parse(*thread, &stat))
                .is_some_and(|row| !row.zombie)
        })
        .collect()
}

#[cfg(test)]
mod tests;
