//! Admitting every prepared entry before a hosted service accepts traffic.

use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::{Mutex, PoisonError},
};

use super::entry::{is_link, published_name, read_bounded};
use super::scan::{find, refusal_code, store_root};
use super::{MAX_REFERENCE_BYTES, PreparedError, REFERENCE, is_staging};

/// Verifies and retains every named Generation before a hosted service accepts traffic.
pub(in crate::backend::kvm) fn preload() -> Result<(), PreparedError> {
    preload_in(&store_root().ok_or(PreparedError::StoreUnset)?)
}

/// The same for one root. An entry that would not launch is logged and passed over: a request for
/// it is refused with the same reason, and every other sandbox of the host is still served.
pub(super) fn preload_in(root: &Path) -> Result<(), PreparedError> {
    // Every facade of a service opens a backend, and each would read a refused entry again.
    static REFUSED: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());
    let entries = std::fs::read_dir(root).map_err(|_| PreparedError::StoreUnreadable)?;
    // A linked root is refused for every entry, so it is not one entry's fault.
    if is_link(root) {
        return Err(PreparedError::Linked);
    }
    let mut refused = REFUSED.lock().unwrap_or_else(PoisonError::into_inner);
    for entry in entries {
        let path = entry.map_err(|_| PreparedError::StoreUnreadable)?.path();
        if path.file_name().is_some_and(is_staging) || !path.is_dir() {
            continue;
        }
        let reference_path = path.join(REFERENCE);
        if !reference_path.exists() || refused.contains(&path) {
            continue;
        }
        let reference = read_bounded(&reference_path, MAX_REFERENCE_BYTES)
            .and_then(|bytes| String::from_utf8(bytes).ok());
        let Some(reference) = reference else {
            // The name says which one reference this entry can answer to, and a request for that
            // reference is still refused, so its damage does not take the whole service down.
            if let Some(name) = published_name(&path) {
                eprintln!("soma: prepared entry {name} has an unreadable reference; not preloaded");
                continue;
            }
            return Err(PreparedError::Damaged);
        };
        let reference = reference.trim();
        let found = if reference.is_empty() {
            Err(PreparedError::Damaged)
        } else {
            find(Some(root), reference)
        };
        match found {
            // The second was removed since the root was listed.
            Ok(_) | Err(PreparedError::NotPrepared) => {}
            Err(error) if error.is_of_one_entry() => {
                let name = path.file_name().unwrap_or_default().display();
                let code = refusal_code(&error);
                eprintln!("soma: prepared entry {name} ({reference:?}) is {code}; not preloaded");
                refused.insert(path);
            }
            Err(error) => return Err(error),
        }
    }
    Ok(())
}
