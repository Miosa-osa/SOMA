//! Keeping the ledger the size of what is live.
//!
//! A release adds a record beside the assignment, and nothing else ever shrank the directory,
//! so every start, reconciliation and usage snapshot read one pair per sandbox the host had
//! ever launched. A released pair is still useful for a while: a peer that lost its `Released`
//! reply replays the request and is answered from it. After a retention period the pair is
//! removed, unless a kernel object still carries the bundle's name, in which case the record
//! stays as the evidence reconciliation reports.

use std::{
    fs, io,
    time::{Duration, SystemTime},
};

use super::{AssignmentRecord, Ledger, read_record};
use crate::{Error, Step};

impl Ledger {
    /// Returns every assignment that has no release record, sorted by file name.
    ///
    /// Released assignments are skipped before they are read, so the cost follows what is
    /// live rather than what was ever launched.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Kernel`] at [`Step::LedgerRead`] or [`Error::LedgerCorrupt`].
    pub(crate) fn unreleased(&self) -> Result<Vec<AssignmentRecord>, Error> {
        let mut records = Vec::new();
        for stem in self.stems()? {
            if self.root.join(format!("{stem}.released")).exists() {
                continue;
            }
            if let Some(record) = read_record(&self.root.join(format!("{stem}.assigned")))? {
                records.push(record);
            }
        }
        Ok(records)
    }

    /// Whether any record, assigned or released, belongs to a bundle with this short name.
    ///
    /// Kernel objects are named by the short form alone, so a new bundle must not share it
    /// with a bundle the ledger still knows.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Kernel`] at [`Step::LedgerRead`].
    pub(crate) fn names_short(&self, short: &str) -> Result<bool, Error> {
        for entry in
            fs::read_dir(&self.root).map_err(|error| Error::io(Step::LedgerRead, &error))?
        {
            let entry = entry.map_err(|error| Error::io(Step::LedgerRead, &error))?;
            if entry.file_name().to_string_lossy().starts_with(short) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Removes every released assignment whose release is older than `retention`, and answers
    /// how many it removed.
    ///
    /// `in_kernel` is asked with a bundle's short name and says whether a kernel object still
    /// carries it; such a record is kept. The assignment is removed before its release record,
    /// so an interrupted removal can only leave a release record with nothing beside it, which
    /// names no assignment and is removed by the next call, never an assignment that looks
    /// live again.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Kernel`] at [`Step::LedgerRead`] when the directory cannot be listed,
    /// or at [`Step::LedgerWrite`] when a record cannot be removed.
    pub(crate) fn prune_released(
        &self,
        retention: Duration,
        in_kernel: &dyn Fn(&str) -> bool,
    ) -> Result<usize, Error> {
        let now = SystemTime::now();
        let mut removed = 0;
        for entry in
            fs::read_dir(&self.root).map_err(|error| Error::io(Step::LedgerRead, &error))?
        {
            let entry = entry.map_err(|error| Error::io(Step::LedgerRead, &error))?;
            let name = entry.file_name().to_string_lossy().into_owned();
            let Some(stem) = name.strip_suffix(".released") else {
                continue;
            };
            // A release whose age cannot be told is treated as fresh and kept.
            let aged = entry
                .metadata()
                .and_then(|meta| meta.modified())
                .ok()
                .and_then(|written| now.duration_since(written).ok())
                .is_some_and(|age| age >= retention);
            if !aged || stem.get(..8).is_none_or(in_kernel) {
                continue;
            }
            for kind in ["ports", "assigned", "released"] {
                match fs::remove_file(self.root.join(format!("{stem}.{kind}"))) {
                    Ok(()) => {}
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    Err(error) => return Err(Error::io(Step::LedgerWrite, &error)),
                }
            }
            removed += 1;
        }
        Ok(removed)
    }
}
