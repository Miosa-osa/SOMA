//! Telling what a command started from what was already running, in one reading of the table.

use std::collections::{BTreeMap, BTreeSet};

use crate::processes::Process;

const INIT_PID: i32 = 1;

/// The pass's time ran out before the answer was known.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Expired;

/// One pass over the process table at the end of a command that began at `since`.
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
/// does. Nor can it tell a process born in the same 10 ms tick as `since`, just before the
/// command: that one counts as the command's (see [`crate::processes::ticks_since_boot`]).
///
/// The guest decides how many processes there are and how deep they descend, so each is read
/// once in a pass, each line of descent is walked once, and `expired` is asked before each read.
pub(super) struct Pass<'a> {
    since: u64,
    survivors: &'a BTreeSet<i32>,
    row: &'a dyn Fn(i32) -> Option<Process>,
    expired: &'a dyn Fn() -> bool,
    rows: BTreeMap<i32, Option<Process>>,
    /// Whether a process is, or descends from, one older than the command.
    tied: BTreeMap<i32, bool>,
}

impl<'a> Pass<'a> {
    /// A pass that reads a process with `row`, which knows neither init nor this process.
    pub(super) const fn new(
        since: u64,
        survivors: &'a BTreeSet<i32>,
        row: &'a dyn Fn(i32) -> Option<Process>,
        expired: &'a dyn Fn() -> bool,
    ) -> Self {
        Self {
            since,
            survivors,
            row,
            expired,
            rows: BTreeMap::new(),
            tied: BTreeMap::new(),
        }
    }

    /// Whether the end of the command must kill `pid`.
    pub(super) fn is_stray(&mut self, pid: i32) -> Result<bool, Expired> {
        let Some(process) = self.read(pid)? else {
            return Ok(false);
        };
        if self.older(&process)
            || [pid, process.group, process.session]
                .iter()
                .any(|id| self.survivors.contains(id))
        {
            return Ok(false);
        }
        for leader in [process.group, process.session] {
            if self.read(leader)?.is_some_and(|row| self.older(&row)) {
                return Ok(false);
            }
        }
        Ok(!self.descends_from_older(pid)?)
    }

    /// Whether [`Pass::is_stray`] asked for `pid` and it had no row.
    pub(super) fn is_absent(&self, pid: i32) -> bool {
        matches!(self.rows.get(&pid), Some(None))
    }

    const fn older(&self, process: &Process) -> bool {
        process.started < self.since
    }

    fn read(&mut self, pid: i32) -> Result<Option<Process>, Expired> {
        if (self.expired)() {
            return Err(Expired);
        }
        Ok(*self
            .rows
            .entry(pid)
            .or_insert_with(|| (pid > INIT_PID).then(|| (self.row)(pid)).flatten()))
    }

    fn descends_from_older(&mut self, pid: i32) -> Result<bool, Expired> {
        let mut walked = Vec::new();
        let mut next = pid;
        let tied = loop {
            if let Some(known) = self.tied.get(&next) {
                break *known;
            }
            let Some(process) = self.read(next)? else {
                break false;
            };
            if self.older(&process) {
                break true;
            }
            // Rows are read one after another, so an identifier used again meanwhile could close
            // a chain into a ring; a process already on the walk ends it.
            self.tied.insert(next, false);
            walked.push(next);
            next = process.parent;
        };
        if tied {
            self.tied.extend(walked.into_iter().map(|pid| (pid, true)));
        }
        Ok(tied)
    }
}
