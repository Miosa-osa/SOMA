//! Reclaiming a leaf name whose launcher died before it could reconcile.
//!
//! A leaf name is deterministic per Instance, so what a killed launcher left behind would
//! otherwise refuse every later launch of that Instance.
//! The jailed child dies with its launcher through the parent-death signal, so an orphan is an
//! empty leaf and an empty jail root: both are removed with `rmdir`, which cannot remove a
//! populated leaf, and nothing here ever kills a process.
//! A leaf that still holds a process, or a name a live owner still holds, is never an orphan and
//! keeps failing closed.
//! Ownership is proven across processes: every launched leaf keeps an exclusive lock on its own
//! directory until its ledger is gone, and the kernel releases that lock only when the owning
//! process lets go or dies, so a leaf is reclaimed only while this launch holds that lock.
//! The in-process count below is the same rule for ledgers that have not made their leaf yet.

use std::{
    collections::BTreeMap,
    fs, io,
    path::Path,
    sync::{Mutex, PoisonError},
    time::{Duration, Instant},
};

use crate::cgroup::CgroupLeaf;

/// How long the kernel is given to finish draining an already empty orphan leaf.
const ORPHAN_REMOVE_DEADLINE: Duration = Duration::from_millis(250);

/// Leaf names owned by ledgers that are alive in this process, with their count.
static LIVE: Mutex<BTreeMap<String, usize>> = Mutex::new(BTreeMap::new());

pub(super) fn claim(leaf: &str) {
    let mut live = LIVE.lock().unwrap_or_else(PoisonError::into_inner);
    *live.entry(leaf.to_owned()).or_insert(0) += 1;
}

pub(super) fn release(leaf: &str) {
    let mut live = LIVE.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(count) = live.get_mut(leaf) {
        *count = count.saturating_sub(1);
        if *count == 0 {
            live.remove(leaf);
        }
    }
}

/// Whether the launching ledger is the only live owner of `leaf` in this process.
fn sole_owner(leaf: &str) -> bool {
    let live = LIVE.lock().unwrap_or_else(PoisonError::into_inner);
    live.get(leaf).is_none_or(|count| *count <= 1)
}

/// Removes an existing, empty leaf and its jail root so the launch can create them afresh.
///
/// Returns whether the leaf is gone; a populated or still owned leaf is left untouched.
pub(crate) fn reclaim_leaf(cgroup_root: &Path, leaf: &str, jail_root: &Path) -> bool {
    if !sole_owner(leaf) {
        return false;
    }
    let Ok(existing) = CgroupLeaf::open_existing(cgroup_root, leaf) else {
        return false;
    };
    // A leaf another live launcher made, in any process, cannot be claimed.
    if !existing.claim() || !matches!(existing.populated(), Ok(false)) {
        return false;
    }
    // The root goes first, while the claimed leaf still reserves the name: once the leaf is
    // gone another launcher may take the name and create a root this call must not touch.
    // A root that cannot be removed is reported by the launch's own `mkdir` of it.
    let _ = fs::remove_dir(jail_root);
    existing
        .remove(Instant::now() + ORPHAN_REMOVE_DEADLINE)
        .is_ok()
}

/// Creates the jail root for a launch that has just created `leaf`, replacing an empty
/// directory a dead launcher left under the same name.
///
/// The caller holds the claim on the leaf it made, so no other live launcher owns the name.
pub(crate) fn create_jail_root(jail_root: &Path, leaf: &str) -> io::Result<()> {
    match fs::create_dir(jail_root) {
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists && sole_owner(leaf) => {
            fs::remove_dir(jail_root)?;
            fs::create_dir(jail_root)
        }
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::NameState;

    #[test]
    fn a_name_is_reclaimable_only_while_one_ledger_owns_it() {
        let leaf = "soma-orphan-ownership-test";
        claim(leaf);
        assert!(sole_owner(leaf));
        claim(leaf);
        assert!(!sole_owner(leaf));
        release(leaf);
        release(leaf);
        release(leaf);
        assert!(sole_owner(leaf));
    }

    #[test]
    fn an_empty_directory_left_under_the_root_name_is_replaced() {
        let parent = std::env::temp_dir().join(format!("soma-orphan-root-{}", std::process::id()));
        let root = parent.join("soma-instance");
        fs::create_dir_all(&root).expect("stale root");
        create_jail_root(&root, "soma-instance").expect("replaced");
        // A root that still holds something is not an orphan and is never emptied.
        fs::write(root.join("kept"), b"").expect("content");
        let refused = create_jail_root(&root, "soma-instance").expect_err("must stay");
        assert_eq!(refused.raw_os_error(), Some(libc::ENOTEMPTY));
        fs::remove_dir_all(&parent).expect("cleanup");
    }

    #[test]
    fn a_leaf_a_live_owner_holds_is_never_reclaimed() {
        let root = tempfile::tempdir().expect("root");
        fs::create_dir(root.path().join("soma-held")).expect("leaf");
        let owner = CgroupLeaf::open_existing(root.path(), "soma-held").expect("owner");
        assert!(owner.claim());
        // A second opener stands in for another launcher process: the lock belongs to the open
        // directory, not to the process, so it is refused the same way.
        let rival = CgroupLeaf::open_existing(root.path(), "soma-held").expect("rival");
        assert!(!rival.claim());
        assert!(!reclaim_leaf(
            root.path(),
            "soma-held",
            &root.path().join("jail")
        ));
        assert_eq!(owner.name_state(), NameState::Held);
        drop(owner);
        assert!(rival.claim(), "a dead owner's leaf is claimable");
    }

    #[test]
    fn a_stale_owner_cannot_kill_or_remove_a_successor_under_its_name() {
        let root = tempfile::tempdir().expect("root");
        let path = root.path().join("soma-reused");
        fs::create_dir(&path).expect("leaf");
        let stale = CgroupLeaf::open_existing(root.path(), "soma-reused").expect("stale");
        fs::remove_dir(&path).expect("removed under its owner");
        fs::create_dir(&path).expect("successor");
        fs::write(path.join("cgroup.kill"), b"").expect("its kill file");
        assert_eq!(stale.name_state(), NameState::Gone);
        assert!(!stale.claim());
        // The kill is aimed at the directory the stale owner opened, which is gone.
        assert!(stale.kill_all().is_err());
        let written = fs::read(path.join("cgroup.kill")).expect("its kill file");
        assert!(written.is_empty(), "the successor was killed");
        assert_eq!(stale.remove(Instant::now()), Ok(()));
        assert!(path.is_dir(), "the successor must survive");
    }

    #[test]
    fn a_leaf_whose_name_cannot_be_examined_is_kept_and_retried() {
        use super::super::{Disposition, JailLedger, Residual, ResidualKind};

        let parent = tempfile::tempdir().expect("parent");
        let (root, aside) = (parent.path().join("cgroup"), parent.path().join("aside"));
        let jail = parent.path().join("jail");
        fs::create_dir_all(root.join("soma-unseen")).expect("leaf");
        fs::write(root.join("soma-unseen/cgroup.kill"), b"").expect("its kill file");
        fs::create_dir(&jail).expect("jail root");
        let mut ledger = JailLedger::new("soma-unseen".into(), jail.clone());
        ledger.record_cgroup(CgroupLeaf::open_existing(&root, "soma-unseen").expect("leaf"));
        ledger.record_jail_root();
        // A file where the cgroup root was makes the leaf's name fail with ENOTDIR: the leaf
        // still exists, it just cannot be seen through its name.
        fs::rename(&root, &aside).expect("hide");
        fs::write(&root, b"").expect("blocker");
        let residual = |kind| Residual {
            kind,
            errno: libc::ENOTDIR,
        };
        assert_eq!(
            ledger.reconcile(Instant::now()),
            Disposition::Incomplete {
                residuals: vec![
                    residual(ResidualKind::JailRoot),
                    residual(ResidualKind::Cgroup)
                ],
            }
        );
        assert!(jail.is_dir() && aside.join("soma-unseen").is_dir());
        fs::remove_file(&root).expect("unblock");
        fs::rename(&aside, &root).expect("restore");
        // Both are retried once the name resolves again: the root goes, and the leaf reaches
        // `rmdir`, which outside cgroupfs trips over the plain file the kill is written to.
        assert_eq!(
            ledger.reconcile(Instant::now()),
            Disposition::Incomplete {
                residuals: vec![Residual {
                    kind: ResidualKind::Cgroup,
                    errno: libc::ENOTEMPTY,
                }],
            }
        );
        assert!(!jail.exists());
    }
}
