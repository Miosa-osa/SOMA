//! Bundles a start could not put back to their base, and the passes that try again.
//!
//! A start that can neither render a bundle's base again nor switch its forwarding off leaves
//! a window the previous process opened with nothing to close it, and a start that cannot read
//! the ledger does not know which bundles those are. Both are tried again for as long as the
//! broker serves. Only bundles a previous process assigned are touched: one this process
//! assigned has the ruleset this process gave it, and rendering its base would close a window
//! it opened on purpose.
//!
//! The start ran alone. A later pass runs beside requests, so who may touch a bundle now is
//! the caller's to decide for each one: the daemon takes the bundle's slot first, as every
//! request working on a bundle does, and leaves one that is busy for the next pass.

use super::{Closed, RestoreReport};
use crate::{AssignmentRecord, Broker};

/// How one bundle is put back to its base; a test stands in the kernel's answer.
pub(crate) type Close<'a> = &'a dyn Fn(&Broker, &AssignmentRecord) -> Closed;

/// What one pass did with one bundle it was to close.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Attempt {
    /// The bundle was this pass's to work on, and this is what became of it.
    Tried(Closed),
    /// Something else is working on the bundle, or its state is not known: it is tried again.
    Later,
    /// The bundle is not one to close: this process assigned it, or it has been released.
    Dropped,
}

/// What a start left open, as far as it knows.
#[derive(Debug, Default)]
pub(crate) struct Unrestored {
    /// Set while the ledger was never read, so every earlier bundle is still to be closed.
    unread: bool,
    /// The short names of the bundles that could be neither restored nor cut off.
    failed: Vec<String>,
}

impl Unrestored {
    /// The state of a start that could not read the ledger.
    pub(crate) fn unread() -> Self {
        Self {
            unread: true,
            failed: Vec::new(),
        }
    }

    /// What `report` says a start could not close.
    pub(crate) fn of(report: &RestoreReport) -> Self {
        Self {
            unread: false,
            failed: report.failed.clone(),
        }
    }

    /// Whether nothing is left to try.
    pub(crate) fn is_empty(&self) -> bool {
        !self.unread && self.failed.is_empty()
    }

    /// Tries once more, and answers what this pass did.
    ///
    /// `attempt` is asked for every bundle still to be closed. A bundle that is released, or
    /// whose namespace is gone, has nothing left to close and is dropped without being asked.
    /// A ledger that still cannot be read leaves everything as it was.
    pub(crate) fn retry(
        &mut self,
        broker: &Broker,
        attempt: &dyn Fn(&AssignmentRecord) -> Attempt,
    ) -> RestoreReport {
        let mut report = RestoreReport::default();
        let Ok(records) = broker.ledger().unreleased() else {
            return report;
        };
        let mut still = Vec::new();
        for record in records {
            let short = record.bundle.short_hex();
            let open = !record.intent.egress().forwards()
                && (self.unread || self.failed.contains(&short))
                && broker.namespace_dir().join(&short).exists();
            if !open {
                continue;
            }
            match attempt(&record) {
                Attempt::Tried(Closed::Restored) => report.restored.push(short),
                Attempt::Tried(Closed::ForwardingOff) => report.forwarding_off.push(short),
                Attempt::Tried(Closed::Failed) => {
                    still.push(short.clone());
                    report.failed.push(short);
                }
                Attempt::Later => still.push(short),
                Attempt::Dropped => {}
            }
        }
        self.unread = false;
        self.failed = still;
        report
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;
    use crate::{BundleId, EgressClass, NetworkIntent, ledger::test_record};

    /// An unreleased record claimed with no egress, whose namespace pin exists.
    fn denied(broker: &Broker, id: u8) -> AssignmentRecord {
        let mut record = test_record(id, 33);
        record.bundle = BundleId::new([id; 16]).expect("id");
        record.intent =
            NetworkIntent::new(EgressClass::Denied, Vec::new(), Vec::new(), record.profile)
                .expect("intent");
        record.intent_digest = record.intent.digest();
        broker
            .ledger()
            .record_assignment(&record)
            .expect("assigned");
        std::fs::create_dir_all(broker.namespace_dir()).expect("pins");
        std::fs::write(broker.namespace_dir().join(record.bundle.short_hex()), b"").expect("pin");
        record
    }

    #[test]
    fn a_bundle_the_start_could_not_close_is_tried_again_until_it_is_closed() {
        let root = tempfile::tempdir().expect("state");
        let broker = Broker::for_test(root.path());
        let (stuck, closed, mine) = (denied(&broker, 1), denied(&broker, 2), denied(&broker, 3));
        let short = |record: &AssignmentRecord| record.bundle.short_hex();
        let asked = RefCell::new(Vec::new());
        // The caller never lets a pass touch a bundle this process assigned.
        let unless_mine = |record: &AssignmentRecord, closed: Closed| {
            if record.bundle == mine.bundle {
                Attempt::Dropped
            } else {
                Attempt::Tried(closed)
            }
        };

        // The start closed one bundle and failed on another; the kernel still refuses.
        let report = RestoreReport {
            failed: vec![short(&stuck)],
            ..RestoreReport::default()
        };
        let mut unrestored = Unrestored::of(&report);
        let refuse = |record: &AssignmentRecord| {
            asked.borrow_mut().push(record.bundle);
            unless_mine(record, Closed::Failed)
        };
        assert_eq!(unrestored.retry(&broker, &refuse).failed, [short(&stuck)]);
        assert!(
            !unrestored.is_empty(),
            "it is still open, so it is tried again"
        );
        // A bundle already closed is not rendered again: that would flush its flows each pass.
        assert_eq!(*asked.borrow(), [stuck.bundle]);

        // A bundle something else is working on is reported as nothing and is kept.
        let busy = |_: &AssignmentRecord| Attempt::Later;
        assert_eq!(unrestored.retry(&broker, &busy), RestoreReport::default());
        assert!(!unrestored.is_empty());

        let accept = |record: &AssignmentRecord| unless_mine(record, Closed::Restored);
        assert_eq!(unrestored.retry(&broker, &accept).restored, [short(&stuck)]);
        assert!(unrestored.is_empty());

        // A start that could not read the ledger closes every earlier bundle once it can, and
        // never one this process assigned, whose window it may have opened itself.
        let mut unread = Unrestored::unread();
        assert!(!unread.is_empty());
        let report = unread.retry(&broker, &accept);
        assert_eq!(report.restored, [short(&stuck), short(&closed)]);
        assert!(unread.is_empty());
    }
}
