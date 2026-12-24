//! Telling an operator which ledger records keep the broker from preparing bundles.

use crate::{Error, Ledger};

/// One line for each unreleased assignment that cannot be read.
///
/// A damaged record is one an operator may have to remove, and a record that could not be read
/// now is one nobody may: it names a bundle that can be healthy, and is read again by itself.
pub(super) fn lines(ledger: &Ledger) -> Vec<String> {
    let unreadable = ledger.survey().map(|(_, unreadable)| unreadable);
    unreadable
        .unwrap_or_default()
        .iter()
        .map(|record| match &record.error {
            Error::LedgerCorrupt => format!(
                "the ledger record {} is damaged; the Instance it names, if that is not damaged too: {}",
                record.stem,
                ledger.claimed_for(record).as_deref().unwrap_or("none")
            ),
            error => format!(
                "the ledger record {} could not be read now: {error}; it is read again, do not remove it",
                record.stem
            ),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{BundleId, ledger::test_record};

    /// Removing the record of a healthy bundle lets the next start take its network away, so a
    /// record that only could not be read is never called damaged.
    #[test]
    fn only_a_damaged_record_is_called_damaged() {
        let root = tempfile::tempdir().expect("ledger");
        let ledger = Ledger::open(root.path()).expect("ledger");
        let damaged = test_record(4, 33);
        ledger.record_assignment(&damaged).expect("assigned");
        let mut bytes = damaged.encode();
        bytes.truncate(100);
        let stem = |id: BundleId| format!("{}-00000001", id.short_hex().repeat(4));
        let file = |id| root.path().join(format!("{}.assigned", stem(id)));
        std::fs::write(file(damaged.bundle), bytes).expect("damaged");
        // Reading a directory fails as a failing disk does, and not as a damaged record.
        let healthy = BundleId::new([9; 16]).expect("id");
        std::fs::create_dir(file(healthy)).expect("unreadable");

        let lines = lines(&ledger);
        assert_eq!(lines.len(), 2);
        assert!(lines[0].contains(&format!("{} is damaged", stem(damaged.bundle))));
        assert!(lines[0].ends_with(&"02".repeat(16)), "{}", lines[0]);
        assert!(lines[1].contains(&format!("{} could not be read now", stem(healthy))));
    }
}
