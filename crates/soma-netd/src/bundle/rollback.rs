//! Bundles whose build failed and whose rollback did not remove everything.
//!
//! No ledger record names such a bundle, so nothing else in this process would come back to it: a
//! start reaps it by its namespace pin, which the half-done rollback may already have removed.
//! It is therefore kept here, with its addresses and its zone out of circulation, until a later
//! pass finds nothing left of it.

use std::sync::{MutexGuard, PoisonError};

use super::Broker;
use crate::{BundleId, ConntrackZone, LeasePair};

/// One bundle that was never finished, and what it was given.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Unbuilt {
    pub(crate) id: BundleId,
    pub(crate) leases: LeasePair,
    pub(crate) zone: ConntrackZone,
}

impl Broker {
    /// Settles one rollback: a complete one hands back what the bundle held, and any other leaves
    /// the bundle to [`Self::roll_back_again`].
    pub(super) fn rolled_back(&self, bundle: Unbuilt, complete: bool) {
        if complete {
            self.set_aside(bundle.leases, bundle.zone);
        } else {
            self.unbuilt().push(bundle);
        }
    }

    /// Tries every rollback that is not complete once more, and answers how many are now and how
    /// many still are not. `roll_back` answers whether nothing is left of a bundle.
    pub(crate) fn roll_back_again(&self, roll_back: &dyn Fn(&Unbuilt) -> bool) -> (usize, usize) {
        let owed = self.unbuilt().clone();
        let mut gone = 0;
        for bundle in owed {
            if roll_back(&bundle) {
                // Its name is free from here on, so it is not looked for again.
                self.unbuilt().retain(|other| *other != bundle);
                self.set_aside(bundle.leases, bundle.zone);
                gone += 1;
            }
        }
        (gone, self.unbuilt().len())
    }

    /// Whether an unfinished bundle has this short name, which no other may be given: its next
    /// rollback would remove the other's objects.
    pub(crate) fn owes_rollback(&self, short: &str) -> bool {
        self.unbuilt()
            .iter()
            .any(|bundle| bundle.id.short_hex() == short)
    }

    fn unbuilt(&self) -> MutexGuard<'_, Vec<Unbuilt>> {
        self.unbuilt.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_rollback_that_failed_is_tried_again_and_only_then_frees_what_the_bundle_held() {
        let root = tempfile::tempdir().expect("state");
        let broker = Broker::for_test(root.path());
        let (leases, zone) = broker.take_leases().expect("leases");
        let id = BundleId::new([7; 16]).expect("id");
        let bundle = Unbuilt { id, leases, zone };

        broker.rolled_back(bundle, false);
        assert!(broker.owes_rollback(&id.short_hex()));
        assert_eq!(broker.roll_back_again(&|_| false), (0, 1));
        let (_, other) = broker.take_leases().expect("leases");
        assert_ne!(other, zone, "what is left of the bundle still uses it");

        assert_eq!(broker.roll_back_again(&|again| *again == bundle), (1, 0));
        assert!(!broker.owes_rollback(&id.short_hex()));
        let (_, freed) = broker.take_leases().expect("leases");
        assert_eq!(freed, zone);
        assert_eq!(
            broker.roll_back_again(&|_| panic!("nothing is left")),
            (0, 0)
        );
    }
}
