//! Which records say that an Instance has no machine and waits to be given one again.

use crate::{OperationKind, StateRecord, TerminalStatus};

use super::{DurableMachine, DurablePhase, TerminalBasis};

impl StateRecord {
    /// Whether this is the record of an Instance that has no running machine and that a
    /// checkpoint can be restored over: one that was stopped with its cleanup complete, an
    /// installed recovery, or a restore over either that has not published its machine.
    ///
    /// A store that keeps such records where they outlive the host asks this of what it writes
    /// (ADR 0120). A document this build cannot read answers no.
    #[must_use]
    pub fn awaits_restore(&self) -> bool {
        serde_json::from_slice::<DurableMachine>(self.as_bytes())
            .is_ok_and(|machine| machine.awaits_restore())
    }
}

impl DurableMachine {
    fn awaits_restore(&self) -> bool {
        match &self.phase {
            DurablePhase::Terminal {
                basis,
                operation: OperationKind::Stop,
                receipt,
                ..
            } => {
                matches!(basis.as_ref(), TerminalBasis::Active { .. })
                    && receipt.terminal_status() == &TerminalStatus::Stopped
                    && receipt.cleanup().is_complete()
            }
            DurablePhase::Recovery { installed, .. } => *installed,
            DurablePhase::Launching { prior_stop, .. } => prior_stop.is_some(),
            _ => false,
        }
    }
}
