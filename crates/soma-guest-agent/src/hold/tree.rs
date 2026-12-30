//! Stopping and starting every program of the workload through its control groups.
//!
//! The kernel's freezer stops a whole group, including what it forks meanwhile, without a signal
//! that a parent, a shell or a debugger could see. It cannot stop the root group, where this
//! agent and most programs live, so those programs are moved into one group of their own for as
//! long as the hold lasts.
//!
//! It would stop this agent like any program, and an image may have moved it: the usual start
//! script of a container engine moves everything in the root group into a group below. So the
//! agent leaves a group before it stops it, and goes back once the group runs again.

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
/// The process that must never stand still: this one, which is init.
const AGENT: &str = "1";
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
    /// The group this agent is in, at whatever depth.
    fn agent_group(&self) -> io::Result<String>;
}

/// What was stopped here, which is what to start again.
#[derive(Debug, Default, Eq, PartialEq)]
pub(super) struct Stopped {
    groups: Vec<String>,
    /// The group the agent left because it had to be stopped.
    agent: Option<String>,
}

impl Stopped {
    /// Stops a whole group, and never the agent with it.
    fn freeze(&mut self, tree: &impl Tree, group: &str) -> io::Result<()> {
        let agent = tree.agent_group()?;
        if is_within(&agent, group) {
            tree.write(ROOT, MEMBERS, AGENT)?;
            self.agent = Some(agent);
        }
        tree.write(group, FREEZE, "1")?;
        self.groups.push(group.to_owned());
        Ok(())
    }
}

/// Whether `group` is `top`, a group directly below the root, or lies in it.
fn is_within(group: &str, top: &str) -> bool {
    group.split('/').next() == Some(top)
}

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
    let mut stopped = Stopped::default();
    if let Err(error) = stopped.freeze(tree, HELD_GROUP) {
        let _ = tree.remove(HELD_GROUP);
        return Err(error);
    }
    let mut others = Vec::new();
    loop {
        // A program that still runs can fork or make a group between two looks, so it is over
        // only after a look that found nothing new and every group at rest.
        let settled = ask(tree, &mut stopped, &mut others, until).unwrap_or(false)
            && stopped.groups.iter().all(|group| at_rest(tree, group));
        if settled {
            return Ok((stopped, ProgramHold::Held));
        }
        if Instant::now() >= until {
            return Ok((stopped, ProgramHold::Incomplete));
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
    stopped: &mut Stopped,
    others: &mut Vec<String>,
    until: Instant,
) -> io::Result<bool> {
    let mut nothing = true;
    // The root group first: a start script that is still moving everything out of it should not
    // get to move the agent into a group that is stopped already.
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
    for group in tree.groups()? {
        if Instant::now() >= until {
            return Ok(false);
        }
        if stopped.groups.contains(&group) || others.contains(&group) {
            continue;
        }
        nothing = false;
        if tree.read(&group, FREEZE).is_ok_and(|now| now.trim() == "1") {
            others.push(group);
        } else {
            // One that cannot be stopped is tried again in the next look.
            let _ = stopped.freeze(tree, &group);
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
pub(super) fn go(tree: &impl Tree, Stopped { groups, agent }: Stopped) {
    // A program runs from the moment it is moved, and one that is held cannot fork.
    for pid in members(tree, HELD_GROUP).unwrap_or_default() {
        let _ = tree.write(ROOT, MEMBERS, &pid.to_string());
    }
    // This includes the group of the programs moved here, for one that would not move back.
    for group in groups {
        let runs = tree.write(&group, FREEZE, "0").is_ok();
        // Only into a group that was told to run again, or the agent would stop there for good.
        if let Some(agent) = agent
            .as_deref()
            .filter(|agent| runs && is_within(agent, &group))
        {
            let _ = tree.write(agent, MEMBERS, AGENT);
        }
    }
    let _ = tree.remove(HELD_GROUP);
}

#[cfg(test)]
mod tests;
