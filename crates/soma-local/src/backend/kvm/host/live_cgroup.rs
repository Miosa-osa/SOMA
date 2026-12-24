//! Keeping a claimed machine alive when the process that started its host is restarted.
//!
//! A machine host is a child of the hosted API. Its machine is addressed through the Instance
//! socket, which any later API process can open, so nothing about the machine needs the parent
//! (ADR 0042). What can still end it is the service manager: stopping the API unit sends the unit's
//! control group a kill, and a host that is still in that group goes with it.
//!
//! A host that has claimed an Instance therefore moves itself out of that group, into a leaf of the
//! delegated subtree the operator named for live machines, before it launches anything. The leaf
//! is the same one a live CPU resize uses, so a later resize finds it. A sterile host that has
//! claimed nothing stays where it is and ends with the unit, which is what an unused pool member
//! should do.
//!
//! Leaving the unit also leaves its accounting. The unit's memory and pids limits are shared by
//! everything in it, so they follow the machines as a limit on the delegated subtree's root, set
//! once when the unit starts (`soma-live-cgroup.sh`), never as a copy on each leaf: a copy per
//! machine would turn one shared cap into one cap each. The leaf only has to be accounted, which it
//! is when the subtree enables the memory and pids controllers.

use std::{
    fs::File,
    io,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

use soma::InstanceId;
use soma_jail::CgroupLeaf;

use super::{
    super::resize::{CGROUP_ROOT, sweep_finished_leaves},
    wire::LiveCgroup,
};

/// How many times joining retries a step that a concurrent change to the subtree can undo.
const ATTEMPTS: usize = 5;
/// The pause between attempts.
const RETRY_PAUSE: Duration = Duration::from_millis(5);
/// The longest pause between looks at a leaf that is slow to drain, so a long wait does not keep
/// taking the lock every launch needs.
const LONGEST_PAUSE: Duration = Duration::from_millis(50);
/// How long teardown retries `rmdir` on a live leaf while the exiting host drains from the kernel.
const REMOVE_WINDOW: Duration = Duration::from_millis(250);

/// What joining did.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Joined {
    /// This host is in its own leaf, outside the unit's control group.
    Moved(Accounting),
    /// No delegated subtree is configured, so the host stays where it started.
    NotConfigured,
    /// A subtree is configured but the move failed; the host stays where it started.
    Failed,
}

/// Whether the leaf is accounted for memory and pids.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Accounting {
    /// The subtree enables the memory and pids controllers, so the leaf's usage is counted under
    /// the root's limit.
    Accounted,
    /// A controller is not enabled in the subtree; the machine moved but is not counted.
    Unaccounted,
}

impl Joined {
    /// What the host tells its parent, or nothing when no subtree is configured.
    pub(super) fn report(self) -> Option<LiveCgroup> {
        match self {
            Self::NotConfigured => None,
            Self::Failed => Some(LiveCgroup {
                joined: false,
                accounted: false,
            }),
            Self::Moved(accounting) => Some(LiveCgroup {
                joined: true,
                accounted: accounting == Accounting::Accounted,
            }),
        }
    }
}

/// Removes the live leaf for `instance` (and sweeps any other empty `-live` leaves) once its
/// machine host has exited.
///
/// A machine host cannot `rmdir` its own leaf while still running inside it (`EBUSY`), so the
/// caller of `cleanup` removes the leaf from outside after the host closes its socket, retrying
/// briefly while the kernel drains the exiting process from `cgroup.procs`. Every `rmdir` runs
/// under [`under_root_lock`] so it can never race with a concurrent [`join`].
///
/// The host just answered its release, so a leaf it has not left yet is no failure: the next sweep
/// takes it.
pub(super) fn remove_leaf(instance: &InstanceId) {
    if let Some(root) = std::env::var_os(CGROUP_ROOT).map(PathBuf::from) {
        let _vacated = remove_leaf_under(&root, instance, Instant::now() + REMOVE_WINDOW);
    }
}

/// Sweeps empty `soma-*-live` leaves under the configured `SOMA_LIVE_CGROUP_ROOT`, if set.
///
/// Called by the process-wide host reaper whenever an adopted machine host exits (idle timeout,
/// guest shutdown, crash, or failed launch) so finished leaves never accumulate between launches.
pub(in crate::backend::kvm) fn sweep_configured_root() {
    let Some(root) = std::env::var_os(CGROUP_ROOT).map(PathBuf::from) else {
        return;
    };
    let _ = under_root_lock(&root, || sweep_finished_leaves(&root));
}

/// Removes the live leaf for `instance` and answers whether it is vacated: `false` means a process
/// still runs in it at `deadline`, or that the subtree could not be read to find out.
fn remove_leaf_under(root: &Path, instance: &InstanceId, deadline: Instant) -> bool {
    let leaf = root.join(leaf_name(instance));
    let mut pause = RETRY_PAUSE;
    loop {
        let outcome = under_root_lock(root, || {
            let result = std::fs::remove_dir(&leaf);
            sweep_finished_leaves(root);
            result
        });
        match outcome {
            // The subtree could not be opened or locked, so nobody looked inside the leaf. Only a
            // leaf that is provably not there is vacated; anything else is not known.
            None => {
                return matches!(
                    std::fs::symlink_metadata(&leaf),
                    Err(error) if error.kind() == io::ErrorKind::NotFound
                );
            }
            Some(Ok(())) => return true,
            Some(Err(err)) if err.kind() == io::ErrorKind::NotFound => return true,
            Some(Err(_)) if Instant::now() >= deadline => {
                return match std::fs::read_to_string(leaf.join("cgroup.procs")) {
                    Ok(members) => members.trim().is_empty(),
                    Err(error) => error.kind() == io::ErrorKind::NotFound,
                };
            }
            Some(Err(_)) => {
                thread::sleep(pause.min(deadline.saturating_duration_since(Instant::now())));
                pause = (pause * 2).min(LONGEST_PAUSE);
            }
        }
    }
}

/// Moves this process into the live leaf for `instance`, when the host is configured for one.
///
/// This is best effort by design: a host that cannot move still serves its machine, it only
/// loses the ability to outlive an API unit stop. The outcome travels to the parent in the launch
/// answer, because a machine host has no log of its own.
pub(super) fn join(instance: &InstanceId) -> Joined {
    match std::env::var_os(CGROUP_ROOT).map(PathBuf::from) {
        Some(root) => join_under(&root, instance, std::process::id()),
        None => Joined::NotConfigured,
    }
}

/// The leaf name a live machine uses; resize looks for the same one.
pub(super) fn leaf_name(instance: &InstanceId) -> String {
    format!("soma-{}-live", instance.as_str())
}

/// Runs `work` while holding an exclusive lock on the subtree's root directory.
///
/// Sweeping removes empty `-live` leaves, and a leaf is empty between its creation and the move
/// into it, so an unsynchronised sweep by another launch can remove the leaf a host is about to
/// join. Every sweep, create, and move therefore happens under this one lock. The lock is on the
/// directory itself because a cgroup directory cannot hold a lock file.
pub(in crate::backend::kvm) fn under_root_lock<T>(
    root: &Path,
    work: impl FnOnce() -> T,
) -> Option<T> {
    let directory = File::open(root).ok()?;
    directory.lock().ok()?;
    let result = work();
    drop(directory);
    Some(result)
}

fn join_under(root: &Path, instance: &InstanceId, pid: u32) -> Joined {
    let joined = under_root_lock(root, || {
        sweep_finished_leaves(root);
        let leaf_name = leaf_name(instance);
        for attempt in 0..ATTEMPTS {
            if attempt > 0 {
                thread::sleep(RETRY_PAUSE);
            }
            let Ok(leaf) = CgroupLeaf::create_cpu_only(root, &leaf_name) else {
                continue;
            };
            if leaf.attach(pid).is_ok() {
                return true;
            }
        }
        false
    });
    if joined != Some(true) {
        return Joined::Failed;
    }
    let leaf = root.join(leaf_name(instance));
    if leaf.join("memory.current").exists() && leaf.join("pids.current").exists() {
        Joined::Moved(Accounting::Accounted)
    } else {
        Joined::Moved(Accounting::Unaccounted)
    }
}

pub(super) mod vacate;

#[cfg(test)]
mod tests;
