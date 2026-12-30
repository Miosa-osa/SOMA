//! When the records of paused sandboxes are brought in step with their copies on permanent disk.

use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::{Mutex, PoisonError},
};

use crate::FileStateStore;

/// Settles the copies of `state_root` as this process first opens it.
///
/// That takes back what a reboot cleared, keeps what an earlier build stopped, and removes the
/// copies an earlier build left behind, before anything is served.
pub(super) fn settle_once(state_root: &Path) {
    static SETTLED: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());
    let mut settled = SETTLED.lock().unwrap_or_else(PoisonError::into_inner);
    // Held meanwhile, so no runtime of this process opens over what is not settled yet.
    if settled.insert(state_root.to_path_buf()) {
        settle(state_root);
    }
}

/// Settles them now. What could not be kept as a sandbox was paused is kept here.
pub(super) fn settle(state_root: &Path) {
    let Some(kept) = crate::backend::kept_records(state_root) else {
        return;
    };
    if let Ok(store) = FileStateStore::open(state_root) {
        store.with_kept(Some(kept)).settle_kept();
    }
}
