//! Emptying the live leaf of an Instance no host answers for.
//!
//! Having no socket does not mean having no process. A host removes its socket before it returns
//! the machine's memory and exits, so the usual member of such a leaf is a host on its way out,
//! which only needs time. The other kind is an orphan: a host whose socket name is gone while it
//! still holds a machine. Nothing can ask that one to leave, so a forced cleanup kills it.

use std::{
    fs::OpenOptions,
    io::Write as _,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use soma::InstanceId;

use super::{
    super::{super::resize::CGROUP_ROOT, HostFailure, channel},
    leaf_name, remove_leaf_under, under_root_lock,
};

/// How long the members of a leaf are given.
#[derive(Clone, Copy)]
struct Windows {
    /// To finish their own release before a forced cleanup kills them.
    grace: Duration,
    /// To leave the leaf in the last wait: after the kill, or in all for a cleanup that may not
    /// kill.
    drain: Duration,
}

/// Bounds chosen to cover a host's own release, which returns the guest's memory; not measured.
const WINDOWS: Windows = Windows {
    grace: Duration::from_secs(5),
    drain: Duration::from_secs(10),
};

/// Waits for every process of an unserved `instance` to leave its live leaf, and removes the leaf.
///
/// With `forced`, members that outstay their grace are killed. Answers `false` only when a process
/// of this Instance is still in the leaf after that. Without a configured subtree there is nothing
/// to look at and nothing is claimed to remain.
pub(in crate::backend::kvm) fn vacate(
    directory: &Path,
    instance: &InstanceId,
    forced: bool,
) -> bool {
    let Some(root) = std::env::var_os(CGROUP_ROOT).map(PathBuf::from) else {
        return true;
    };
    let unserved = || {
        matches!(
            channel::connect(directory, instance),
            Err(HostFailure::Absent)
        )
    };
    vacate_under(&root, instance, forced, unserved, WINDOWS)
}

fn vacate_under(
    root: &Path,
    instance: &InstanceId,
    forced: bool,
    unserved: impl FnOnce() -> bool,
    windows: Windows,
) -> bool {
    if forced {
        if remove_leaf_under(root, instance, Instant::now() + windows.grace) {
            return true;
        }
        // A host binds its socket before it joins its leaf, and joins under this lock. So while the
        // lock is held, an unserved Instance has no newly launched host in the leaf to be killed.
        let killed = under_root_lock(root, || {
            unserved() && kill_members(&root.join(leaf_name(instance)))
        });
        if killed != Some(true) {
            // Whatever is in the leaf stays, unless it left by itself in the meantime.
            return remove_leaf_under(root, instance, Instant::now());
        }
    }
    remove_leaf_under(root, instance, Instant::now() + windows.drain)
}

/// Kills every process in the leaf, including any it is forking, and answers whether the kernel
/// took the request.
fn kill_members(leaf: &Path) -> bool {
    OpenOptions::new()
        .write(true)
        .open(leaf.join("cgroup.kill"))
        .and_then(|mut kill| kill.write_all(b"1"))
        .is_ok()
}

#[cfg(test)]
mod tests {
    use std::{fs, thread};

    use super::*;

    const SHORT: Windows = Windows {
        grace: Duration::from_millis(30),
        drain: Duration::from_millis(60),
    };

    /// A plain directory standing in for a leaf with one member; the kernel is not involved.
    fn occupied() -> (tempfile::TempDir, InstanceId, PathBuf) {
        let root = tempfile::tempdir().expect("temp root");
        let instance = InstanceId::new("88888888888888888888888888888888").expect("instance");
        let leaf = root.path().join(leaf_name(&instance));
        fs::create_dir(&leaf).expect("leaf");
        fs::write(leaf.join("cgroup.procs"), "42\n").expect("member");
        fs::write(leaf.join("cgroup.kill"), "").expect("kill file");
        (root, instance, leaf)
    }

    fn empty(leaf: &Path) {
        fs::remove_file(leaf.join("cgroup.kill")).expect("kill file");
        fs::remove_file(leaf.join("cgroup.procs")).expect("member");
    }

    fn kill_requested(leaf: &Path) -> bool {
        fs::read_to_string(leaf.join("cgroup.kill")).is_ok_and(|value| value == "1")
    }

    #[test]
    fn an_exiting_host_is_waited_for_and_never_killed() {
        for forced in [false, true] {
            let (root, instance, leaf) = occupied();
            let exiting = thread::spawn({
                let leaf = leaf.clone();
                move || {
                    thread::sleep(Duration::from_millis(400));
                    let killed = kill_requested(&leaf);
                    empty(&leaf);
                    killed
                }
            });
            let served = || panic!("nothing outstayed its grace");
            assert!(vacate_under(
                root.path(),
                &instance,
                forced,
                served,
                WINDOWS
            ));
            assert!(!exiting.join().expect("exiting host"));
            assert!(!leaf.exists());
        }
    }

    #[test]
    fn a_forced_cleanup_kills_an_orphan_and_waits_for_it_to_leave() {
        let (root, instance, leaf) = occupied();
        let kernel = thread::spawn({
            let leaf = leaf.clone();
            move || {
                let deadline = Instant::now() + Duration::from_secs(5);
                while !kill_requested(&leaf) {
                    assert!(Instant::now() < deadline, "the orphan was never killed");
                    thread::sleep(Duration::from_millis(1));
                }
                empty(&leaf);
            }
        });
        let windows = Windows {
            drain: WINDOWS.drain,
            ..SHORT
        };
        assert!(vacate_under(root.path(), &instance, true, || true, windows));
        kernel.join().expect("kernel");
        assert!(!leaf.exists());
    }

    #[test]
    fn an_orphan_is_not_killed_or_called_gone_by_a_graceful_cleanup() {
        let (root, instance, leaf) = occupied();
        assert!(!vacate_under(root.path(), &instance, false, || true, SHORT));
        assert!(!kill_requested(&leaf));
    }

    #[test]
    fn a_host_that_answers_again_is_not_killed() {
        let (root, instance, leaf) = occupied();
        assert!(!vacate_under(root.path(), &instance, true, || false, SHORT));
        assert!(!kill_requested(&leaf));
    }

    #[test]
    fn a_member_that_survives_the_kill_is_still_reported() {
        let (root, instance, leaf) = occupied();
        assert!(!vacate_under(root.path(), &instance, true, || true, SHORT));
        assert!(kill_requested(&leaf));
    }
}
