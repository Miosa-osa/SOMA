//! The record names the ledger holds, kept in memory after one read of the directory.
//!
//! A new bundle must not share its short name with any bundle the ledger still knows, and that
//! used to be answered by listing the whole directory for every bundle built. The directory is
//! as large as everything live plus an hour of releases, so the listing was the dominant cost of
//! a claim that found the pool empty. The names are read once and then follow every record this
//! ledger writes or prunes.
//!
//! This is sound only because one process owns a ledger directory at a time, which the broker's
//! instance lock guarantees. The index may name a record that is already gone, which costs a
//! redrawn identity; it never misses one this ledger wrote, because a record is added the moment
//! its file exists and before it is made durable.

use std::{
    collections::BTreeSet,
    fs,
    ops::Bound,
    path::Path,
    sync::{Mutex, MutexGuard},
};

use crate::{Error, Step};

/// The kinds of record a bundle and generation can have.
const KINDS: [&str; 3] = [".assigned", ".released", ".ports"];

/// The stem, bundle identity and generation, of every record in one ledger directory.
#[derive(Debug, Default)]
pub(super) struct Names(Mutex<Option<BTreeSet<String>>>);

impl Names {
    fn lock(&self) -> MutexGuard<'_, Option<BTreeSet<String>>> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Adds the record a file was just created for.
    ///
    /// Before the directory was first read there is nothing to add to: that read happens later
    /// and finds the file.
    pub(super) fn created(&self, path: &Path) {
        let stem = path.file_stem().map(|stem| stem.to_string_lossy());
        if let (Some(names), Some(stem)) = (self.lock().as_mut(), stem) {
            names.insert(stem.into_owned());
        }
    }

    /// Drops a stem whose every record was removed.
    pub(super) fn removed(&self, stem: &str) {
        if let Some(names) = self.lock().as_mut() {
            names.remove(stem);
        }
    }

    /// Whether any record belongs to a bundle with this short name.
    ///
    /// The directory is listed by the first call only.
    pub(super) fn any_with_short(&self, root: &Path, short: &str) -> Result<bool, Error> {
        let mut names = self.lock();
        let names = match names.as_mut() {
            Some(names) => names,
            None => names.insert(read(root)?),
        };
        let from = (Bound::Included(short), Bound::Unbounded);
        Ok(names
            .range::<str, _>(from)
            .next()
            .is_some_and(|stem| stem.starts_with(short)))
    }
}

fn read(root: &Path) -> Result<BTreeSet<String>, Error> {
    let mut names = BTreeSet::new();
    for entry in fs::read_dir(root).map_err(|error| Error::io(Step::LedgerRead, &error))? {
        let entry = entry.map_err(|error| Error::io(Step::LedgerRead, &error))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if let Some(stem) = KINDS.iter().find_map(|kind| name.strip_suffix(kind)) {
            names.insert(stem.to_owned());
        }
    }
    Ok(names)
}
