//! The in-memory projection of the ledger, kept in step with every append.
//!
//! A replayed claim and a repeated Destroy are answered from here, so neither one reads the
//! directory, and it knows which workers are closed and therefore which records may be retired.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use super::{ClaimRecord, LedgerError, Record, RecordKind, fold};
use crate::{InstanceId, OperationId, Phase, WorkerId, WorkerLedgerEntry};

#[derive(Debug, Default)]
pub(super) struct Index {
    entries: BTreeMap<WorkerId, WorkerLedgerEntry>,
    sequences: BTreeMap<WorkerId, Vec<u64>>,
    claims: BTreeMap<OperationId, ClaimRecord>,
    /// The worker last assigned to each Instance.
    instances: BTreeMap<InstanceId, WorkerId>,
    /// Closed workers a claim once took, oldest first; they answer replays.
    closed: VecDeque<WorkerId>,
    /// Closed workers no claim ever took; nothing can ask about them again.
    unclaimed: VecDeque<WorkerId>,
    /// Workers with a record admitted and not yet written.
    writing: BTreeSet<WorkerId>,
    /// The first violation; from then on the projection is not trusted and nothing is retired.
    fault: Option<LedgerError>,
}

impl Index {
    /// Admits `record` as the next one of its worker, until [`Self::end`]; answers `false` while
    /// an earlier record of that worker is still being written.
    ///
    /// The check is the fold itself, over a copy of the one entry the record touches.
    pub(super) fn begin(&mut self, record: &Record) -> Result<bool, LedgerError> {
        if self.writing.contains(&record.worker) {
            return Ok(false);
        }
        let mut trial: BTreeMap<_, _> = self
            .entries
            .get(&record.worker)
            .map(|entry| (record.worker, entry.clone()))
            .into_iter()
            .collect();
        fold(&mut trial, 0, record)?;
        Ok(self.writing.insert(record.worker))
    }

    /// Ends the write [`Self::begin`] admitted, whether or not it succeeded.
    pub(super) fn end(&mut self, worker: WorkerId) {
        self.writing.remove(&worker);
    }

    /// Folds one durable record in and returns whether it closed its worker.
    pub(super) fn apply(&mut self, seq: u64, record: &Record) -> bool {
        self.sequences.entry(record.worker).or_default().push(seq);
        if let Some(claim) = ClaimRecord::of(record) {
            self.claims.entry(claim.operation).or_insert(claim);
        }
        if let Err(violation) = fold(&mut self.entries, seq, record) {
            self.fault.get_or_insert(violation);
            return false;
        }
        let Some(entry) = self.entries.get(&record.worker) else {
            return false;
        };
        if record.kind == RecordKind::Assigned
            && let Some(instance) = entry.instance
        {
            self.instances.insert(instance, record.worker);
        }
        if entry.phase != Phase::Dead {
            return false;
        }
        if entry.operation.is_some() {
            self.closed.push_back(record.worker);
        } else {
            self.unclaimed.push_back(record.worker);
        }
        true
    }

    pub(super) fn claim_of(&self, operation: OperationId) -> Option<ClaimRecord> {
        self.claims.get(&operation).copied()
    }

    pub(super) fn assigned_to(
        &self,
        instance: InstanceId,
    ) -> Result<Option<WorkerLedgerEntry>, LedgerError> {
        self.trusted()?;
        Ok(self
            .instances
            .get(&instance)
            .and_then(|worker| self.entries.get(worker))
            .cloned())
    }

    pub(super) fn entry(&self, worker: WorkerId) -> Result<Option<WorkerLedgerEntry>, LedgerError> {
        self.trusted()?;
        Ok(self.entries.get(&worker).cloned())
    }

    pub(super) fn has_nonterminal(&self) -> Result<bool, LedgerError> {
        self.trusted()?;
        Ok(self
            .entries
            .values()
            .any(|entry| entry.phase.is_nonterminal()))
    }

    /// The closed workers beyond the newest `retained` claimed ones.
    pub(super) fn due(&self, retained: usize) -> Vec<WorkerId> {
        if self.fault.is_some() {
            return Vec::new();
        }
        let surplus = self.closed.len().saturating_sub(retained);
        self.unclaimed
            .iter()
            .chain(self.closed.iter().take(surplus))
            .copied()
            .collect()
    }

    /// Every sequence recorded for `workers`.
    pub(super) fn sequences(&self, workers: &[WorkerId]) -> Vec<u64> {
        workers
            .iter()
            .filter_map(|worker| self.sequences.get(worker))
            .flatten()
            .copied()
            .collect()
    }

    /// Every operation that claimed one of `workers`.
    pub(super) fn operations(&self, workers: &[WorkerId]) -> Vec<OperationId> {
        workers
            .iter()
            .filter_map(|worker| self.entries.get(worker)?.operation)
            .collect()
    }

    /// Drops closed workers and everything they answered for.
    ///
    /// The queues are swept once for the whole batch, so a first pass over a large ledger costs
    /// one walk of each queue and not one walk per retired worker.
    pub(super) fn forget(&mut self, workers: &[WorkerId]) {
        let gone: BTreeSet<WorkerId> = workers.iter().copied().collect();
        self.closed.retain(|closed| !gone.contains(closed));
        self.unclaimed.retain(|closed| !gone.contains(closed));
        for worker in gone {
            self.sequences.remove(&worker);
            let Some(entry) = self.entries.remove(&worker) else {
                continue;
            };
            if let Some(operation) = entry.operation
                && self.claims.get(&operation).map(|claim| claim.worker) == Some(worker)
            {
                self.claims.remove(&operation);
            }
            if let Some(instance) = entry.instance
                && self.instances.get(&instance) == Some(&worker)
            {
                self.instances.remove(&instance);
            }
        }
    }

    const fn trusted(&self) -> Result<(), LedgerError> {
        match self.fault {
            Some(violation) => Err(violation),
            None => Ok(()),
        }
    }
}
