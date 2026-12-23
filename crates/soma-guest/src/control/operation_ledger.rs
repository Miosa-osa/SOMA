//! Replay protection for operation identities that never runs out.
//!
//! One Instance keeps one session for its whole life, and every file chunk, terminal read, and
//! workspace request spends one identity. A ledger that refused the request after a fixed count
//! therefore ended a healthy session, and the Instance with it, after a few hours of ordinary
//! use. This one remembers the launch identity for the whole session and the most recent
//! [`RECENT_OPERATIONS`] others, and forgets the oldest when it admits one more.
//!
//! Record replay is the authenticated channel's job: its record counters refuse a record seen
//! before. What the ledger adds is refusing a peer that names recent work twice, and both
//! peers run this same window, so they agree on which identities are still spent.

use std::collections::{HashSet, VecDeque};

use crate::OperationId;

/// How many identities besides the launch identity stay spent at once.
const RECENT_OPERATIONS: usize = 65_535;

pub(super) struct OperationLedger {
    launch: OperationId,
    recent: HashSet<OperationId>,
    order: VecDeque<OperationId>,
}

impl OperationLedger {
    pub(super) fn new(launch: OperationId) -> Self {
        Self {
            launch,
            recent: HashSet::new(),
            order: VecDeque::new(),
        }
    }

    /// Spends one identity, refusing the launch identity and any still remembered.
    pub(super) fn reserve(&mut self, operation: OperationId) -> bool {
        if operation == self.launch || !self.recent.insert(operation) {
            return false;
        }
        self.order.push_back(operation);
        if self.order.len() > RECENT_OPERATIONS
            && let Some(oldest) = self.order.pop_front()
        {
            self.recent.remove(&oldest);
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_reuse() {
        let launch = operation(1);
        let mut ledger = OperationLedger::new(launch);

        assert!(ledger.reserve(operation(2)));
        assert!(!ledger.reserve(operation(2)));
        assert!(!ledger.reserve(launch));
    }

    #[test]
    fn a_session_outlives_the_window_and_still_refuses_recent_and_launch_identities() {
        let launch = operation(1);
        let mut ledger = OperationLedger::new(launch);
        let window = u128::try_from(RECENT_OPERATIONS).expect("window fits u128");
        // Three windows of fresh identities: the old fixed bound refused the first one past it.
        let last = 1 + window * 3;
        for value in 2..=last {
            assert!(ledger.reserve(operation(value)));
        }

        assert!(!ledger.reserve(operation(last)));
        assert!(!ledger.reserve(operation(last - window + 1)));
        assert!(!ledger.reserve(launch));
        assert_eq!(ledger.recent.len(), RECENT_OPERATIONS);
        assert_eq!(ledger.order.len(), RECENT_OPERATIONS);
    }

    fn operation(value: u128) -> OperationId {
        OperationId::new(value.to_be_bytes()).expect("nonzero operation")
    }
}
