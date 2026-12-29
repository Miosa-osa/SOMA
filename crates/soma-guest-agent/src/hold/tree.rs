//! Stopping and starting every program of the workload through its control groups.
//!
//! The kernel's freezer stops a whole group, including what it forks meanwhile, without a signal
//! that a parent, a shell or a debugger could see. It cannot stop the root group, where this
//! agent and most programs live, so those programs are moved into one group of their own for as
//! long as the hold lasts.

use std::io;
use std::thread;
use std::time::{Duration, Instant};

use soma_guest::ProgramHold;

/// The group the programs of the root group stand in while they are held.
const HELD_GROUP: &str = "soma-held";
/// The root of the hierarchy, as a group.
const ROOT: &str = "";
const MEMBERS: &str = "cgroup.procs";
const FREEZE: &str = "cgroup.freeze";
const EVENTS: &str = "cgroup.events";
/// Wait between two looks at the groups. The workload stands still meanwhile, so it is short.
const POLL: Duration = Duration::from_micros(200);

/// One control group hierarchy; a group is named by its path below the root.
pub(super) trait Tree {
    /// The groups directly below the root.
    fn groups(&self) -> io::Result<Vec<String>>;
    fn read(&self, group: &str, file: &str) -> io::Result<String>;
    fn write(&self, group: &str, file: &str, value: &str) -> io::Result<()>;
    fn make(&self, group: &str) -> io::Result<()>;
    fn remove(&self, group: &str) -> io::Result<()>;
    /// Whether `pid` is a program of the workload, and not the agent or a kernel thread.
    fn is_program(&self, pid: i32) -> bool;
}

/// The groups that were stopped here, which are the ones to start again.
#[derive(Debug, Eq, PartialEq)]
pub(super) struct Stopped(Vec<String>);

/// Stops every program, and says whether all of them were seen to stand still by `until`.
///
/// A program that is not still by then stays asked: it is inside a system call, and stops before
/// it runs an instruction of its own again.
///
/// # Errors
///
/// Returns the failure of a kernel that cannot stop a group; nothing is stopped then.
pub(super) fn stop(tree: &impl Tree, until: Instant) -> io::Result<(Stopped, ProgramHold)> {
    match tree.make(HELD_GROUP) {
        Err(error) if error.kind() != io::ErrorKind::AlreadyExists => return Err(error),
        _ => {}
    }
    if let Err(error) = tree.write(HELD_GROUP, FREEZE, "1") {
        let _ = tree.remove(HELD_GROUP);
        return Err(error);
    }
    let mut stopped = vec![HELD_GROUP.to_owned()];
    let mut others = Vec::new();
    loop {
        // A program that still runs can fork or make a group between two looks, so it is over
        // only after a look that found nothing new and every group at rest.
        let settled = ask(tree, &mut stopped, &mut others, until).unwrap_or(false)
            && stopped.iter().all(|group| at_rest(tree, group));
        if settled {
            return Ok((Stopped(stopped), ProgramHold::Held));
        }
        if Instant::now() >= until {
            return Ok((Stopped(stopped), ProgramHold::Incomplete));
        }
        thread::sleep(POLL);
    }
}

/// Asks whatever is not asked yet to stop, and answers whether there was nothing. It gives up at
/// `until`, however much a workload has made to go through.
///
/// `others` are the groups that stood still before, such as a paused container. They are not
/// ours to start again.
fn ask(
    tree: &impl Tree,
    stopped: &mut Vec<String>,
    others: &mut Vec<String>,
    until: Instant,
) -> io::Result<bool> {
    let mut nothing = true;
    for group in tree.groups()? {
        if Instant::now() >= until {
            return Ok(false);
        }
        if stopped.contains(&group) || others.contains(&group) {
            continue;
        }
        nothing = false;
        if tree.read(&group, FREEZE).is_ok_and(|now| now.trim() == "1") {
            others.push(group);
        } else if tree.write(&group, FREEZE, "1").is_ok() {
            stopped.push(group);
        }
    }
    for pid in members(tree, ROOT)? {
        if Instant::now() >= until {
            return Ok(false);
        }
        if tree.is_program(pid) {
            nothing = false;
            // One that has gone meanwhile fails here, and is not listed the next time.
            let _ = tree.write(HELD_GROUP, MEMBERS, &pid.to_string());
        }
    }
    Ok(nothing)
}

/// Whether nothing in `group` runs; a group that has gone runs nothing.
fn at_rest(tree: &impl Tree, group: &str) -> bool {
    match tree.read(group, EVENTS) {
        Ok(events) => events.lines().any(|line| line == "frozen 1"),
        Err(error) => error.kind() == io::ErrorKind::NotFound,
    }
}

fn members(tree: &impl Tree, group: &str) -> io::Result<Vec<i32>> {
    let listed = tree.read(group, MEMBERS)?;
    Ok(listed.lines().filter_map(|pid| pid.parse().ok()).collect())
}

/// Starts what [`stop`] stopped, and puts the programs of the root group back.
pub(super) fn go(tree: &impl Tree, Stopped(groups): Stopped) {
    // A program runs from the moment it is moved, and one that is held cannot fork.
    for pid in members(tree, HELD_GROUP).unwrap_or_default() {
        let _ = tree.write(ROOT, MEMBERS, &pid.to_string());
    }
    // This includes the group of the programs moved here, for one that would not move back.
    for group in groups {
        let _ = tree.write(&group, FREEZE, "0");
    }
    let _ = tree.remove(HELD_GROUP);
}

#[cfg(test)]
mod tests;
