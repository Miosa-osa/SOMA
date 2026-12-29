//! The ends of torn down workers, and those the ledger still has to take.
//!
//! Nothing tears a closed worker down again, so an end the ledger refused is kept here and
//! written later. Until then a start would find the worker open and take it for a running one.

use std::{collections::VecDeque, sync::MutexGuard};

use super::DestroyReason;
use crate::{
    LeaseGeneration, LedgerError, Phase, Pool, Record, RecordKind, ResourceBroker, WorkerId,
    WorkerIdentity, WorkerLauncher,
};

/// The end of one worker that is already torn down.
#[derive(Clone, Copy, Debug)]
pub(crate) struct End {
    pub(super) worker: WorkerId,
    pub(super) generation: LeaseGeneration,
    pub(super) identity: WorkerIdentity,
    pub(super) reason: DestroyReason,
}

impl<L: WorkerLauncher, R: ResourceBroker> Pool<L, R> {
    /// Records that the teardown of a worker begins.
    pub(super) fn record_destroying(&self, end: &End) -> Result<(), LedgerError> {
        let record = Record::new(
            RecordKind::Destroying,
            end.worker,
            end.generation,
            self.digest(),
        )
        .detail(end.reason as u8)
        .identity(end.identity);
        self.record(&record).map(drop)
    }

    /// Closes the ledger entry of a worker that is torn down, or keeps its end for a later
    /// [`Pool::write_ends`]. Returns whether the entry is closed.
    pub(super) fn close_entry(&self, end: End) -> bool {
        let closed = self.write_end(&end).is_ok();
        if !closed {
            self.unwritten_ends().push_back(end);
        }
        closed
    }

    /// Writes the ends the ledger could not take before, oldest first, until one fails again.
    pub(crate) fn write_ends(&self) {
        let mut ends = self.unwritten_ends();
        while let Some(end) = ends.pop_front() {
            if self.write_end(&end).is_err() {
                // Last from now on, so one that can never be written holds up no other.
                ends.push_back(end);
                return;
            }
        }
    }

    /// Writes what the entry still lacks: the ledger takes no `Dead` without a `Destroying`, and
    /// a reconciliation may have closed the entry meanwhile.
    fn write_end(&self, end: &End) -> Result<(), LedgerError> {
        match self.ledger().entry(end.worker)?.map(|entry| entry.phase) {
            None | Some(Phase::Dead) => return Ok(()),
            Some(Phase::Destroying) => {}
            Some(_) => self.record_destroying(end)?,
        }
        let record = Record::new(RecordKind::Dead, end.worker, end.generation, self.digest())
            .detail(end.reason as u8);
        self.record(&record).map(drop)
    }

    fn unwritten_ends(&self) -> MutexGuard<'_, VecDeque<End>> {
        self.ends
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}
