//! Reading the ledger as a whole, past the records that cannot be read.

use std::fmt::Write as _;

use super::{AssignmentRecord, Ledger, read_record};
use crate::{Error, InstanceId, NetworkIntent};

/// One unreleased assignment that could not be read.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Unreadable {
    /// The name every ledger file of the assignment begins with: its bundle and generation.
    pub(crate) stem: String,
    /// [`Error::LedgerCorrupt`] for a damaged record; anything else is a failure to read it now.
    pub(crate) error: Error,
}

impl Unreadable {
    /// The short name the kernel objects of its bundle carry.
    pub(crate) fn short(&self) -> &str {
        self.stem.get(..8).unwrap_or(&self.stem)
    }
}

impl Ledger {
    /// Returns every assignment that has no release record, sorted by file name.
    ///
    /// Released assignments are skipped before they are read, so the cost follows what is
    /// live rather than what was ever launched.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Kernel`] at [`Step::LedgerRead`](crate::Step::LedgerRead) or
    /// [`Error::LedgerCorrupt`].
    pub(crate) fn unreleased(&self) -> Result<Vec<AssignmentRecord>, Error> {
        let (records, unreadable) = self.survey()?;
        unreadable
            .into_iter()
            .next()
            .map_or(Ok(records), |first| Err(first.error))
    }

    /// Returns what [`Self::unreleased`] does, and beside it each record that cannot be read.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Kernel`] when the directory cannot be listed.
    pub(crate) fn survey(&self) -> Result<(Vec<AssignmentRecord>, Vec<Unreadable>), Error> {
        let (mut records, mut unreadable) = (Vec::new(), Vec::new());
        for stem in self.stems()? {
            if self.root.join(format!("{stem}.released")).exists() {
                continue;
            }
            match read_record(&self.root.join(format!("{stem}.assigned"))) {
                Ok(record) => records.extend(record),
                Err(error) => unreadable.push(Unreadable { stem, error }),
            }
        }
        Ok((records, unreadable))
    }

    /// Whether `owner` was given exactly this intent for `instance` before, as far as the
    /// records that can be read say. A released assignment counts until it is pruned.
    pub(crate) fn gave(&self, instance: InstanceId, owner: u32, intent: &NetworkIntent) -> bool {
        self.stems().is_ok_and(|stems| {
            stems.iter().any(|stem| {
                let read = read_record(&self.root.join(format!("{stem}.assigned")));
                matches!(read, Ok(Some(record))
                    if record.instance == instance
                        && record.owner == owner
                        && record.intent == *intent)
            })
        })
    }

    /// The Instance a damaged record names, in hexadecimal, when it still has those bytes.
    ///
    /// They may be what is damaged, so this helps an operator to look and decides nothing.
    pub(crate) fn claimed_for(&self, damaged: &Unreadable) -> Option<String> {
        let bytes = std::fs::read(self.root.join(format!("{}.assigned", damaged.stem))).ok()?;
        let instance = super::record::instance_bytes(&bytes)?;
        Some(instance.iter().fold(String::new(), |mut hex, byte| {
            let _ = write!(hex, "{byte:02x}");
            hex
        }))
    }
}
