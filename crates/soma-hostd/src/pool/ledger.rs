//! The durable append-only ledger of worker lifecycle, claims, and transfer steps.
//!
//! Every record is one checksummed file named by its sequence number.
//! It is written and synced under a temporary name and then linked to its final one, so a
//! crash at any point leaves either the whole record or none of it.
//! Records are never rewritten; the projection in [`Ledger::entries`] folds them in order
//! and fails closed on a corrupt record or an invariant violation such as a sterile record
//! after an assignment.
//! One process owns the directory at a time, and the records of long-closed workers are
//! retired, so all that grows with the age of the host is sixteen bytes per retired operation.

mod claim;
mod error;
mod files;
mod fold;
mod index;
mod record;
mod shapes;
mod tombstones;

use std::{
    collections::BTreeMap,
    fs::{self, File},
    path::{Path, PathBuf},
    sync::{
        Condvar, Mutex, MutexGuard,
        atomic::{AtomicU64, Ordering},
    },
};

pub use claim::ClaimRecord;
pub use error::LedgerError;
pub use record::{RECORD_LEN, Record, RecordKind, now_nanos};

use fold::fold;
use index::Index;
use tombstones::Tombstones;

use crate::{InstanceId, OperationId, PoolKeyDigest, ValidShape, WorkerId, WorkerLedgerEntry};

/// How many closed, once-claimed workers keep their records.
///
/// A closed worker is what answers a replayed Launch or Destroy, so this is the replay window.
/// Beyond it a replayed Launch is refused rather than answered, because only the identity of its
/// operation is kept, and a repeated Destroy finds no record of its Instance.
const RETAINED_CLOSED: usize = 4096;

/// How many workers are retired at a time, so the cost is paid once in a while and in a bounded
/// amount.
const RETIRE_BATCH: usize = 64;

/// One ledger directory, owned exclusively for as long as this value lives.
#[derive(Debug)]
pub struct Ledger {
    root: PathBuf,
    next: AtomicU64,
    /// The projection the hot paths read instead of the directory; it also serializes a
    /// retirement against a listing of the directory.
    index: Mutex<Index>,
    /// Wakes an append waiting for an earlier record of the same worker to be written.
    written: Condvar,
    /// The operations whose records were retired; taken after `index` where both are held.
    tombstones: Mutex<Tombstones>,
    /// The closed workers kept before the oldest are retired.
    retained: usize,
    /// Holds the ownership lock; the kernel releases it when the process ends.
    _owner: File,
}

impl Ledger {
    /// Opens or creates the ledger, takes exclusive ownership of it, and resumes after the
    /// highest existing sequence.
    ///
    /// A record cut short at the very end is set aside: its append never returned, so nothing
    /// was done on the strength of it.
    ///
    /// # Errors
    ///
    /// Returns [`LedgerError::Owned`] when another ledger holds the directory,
    /// [`LedgerError::Open`] when it is unusable, and [`LedgerError::Corrupt`] when any other
    /// record is damaged.
    pub fn open(root: &Path) -> Result<Self, LedgerError> {
        Self::open_retaining(root, RETAINED_CLOSED)
    }

    fn open_retaining(root: &Path, retained: usize) -> Result<Self, LedgerError> {
        fs::create_dir_all(root).map_err(|error| LedgerError::Open(error.kind()))?;
        let owner = files::own(root)?;
        let tombstones = Tombstones::load(root).map_err(|error| LedgerError::Open(error.kind()))?;
        let highest = files::sequences(root)?.last().copied().unwrap_or(0);
        files::discard_unpublished(root)?;
        files::finish_retirement(root).map_err(|error| LedgerError::Open(error.kind()))?;
        files::set_torn_tail_aside(root)?;
        let mut index = Index::default();
        for (seq, record) in files::records(root)? {
            index.apply(seq, &record);
        }
        let ledger = Self {
            root: root.to_path_buf(),
            next: AtomicU64::new(highest + 1),
            index: Mutex::new(index),
            written: Condvar::new(),
            tombstones: Mutex::new(tombstones),
            retained,
            _owner: owner,
        };
        ledger.retire(&mut ledger.index());
        Ok(ledger)
    }

    /// Returns the directory.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Appends one record durably and returns its sequence number.
    ///
    /// The record is checked against its worker's last one, and no other record of that worker is
    /// written until this one is, so a caller that acts on an entry which has moved on, or whose
    /// own earlier append failed, is refused here and can never write a ledger no start will read.
    ///
    /// # Errors
    ///
    /// Returns [`LedgerError::Invariant`], with nothing written, for a record that may not follow
    /// the worker's last one, [`LedgerError::Contended`] when the name exists, or
    /// [`LedgerError::Write`].
    pub fn append(&self, record: &Record) -> Result<u64, LedgerError> {
        let mut index = self.index();
        while !index.begin(record)? {
            index = self
                .written
                .wait(index)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
        let seq = self.next.fetch_add(1, Ordering::AcqRel);
        drop(index);
        let written = files::append(&self.root, seq, record);
        let mut index = self.index();
        index.end(record.worker);
        self.written.notify_all();
        written?;
        if index.apply(seq, record) {
            self.retire(&mut index);
        }
        Ok(seq)
    }

    /// Reads every record in sequence order.
    ///
    /// # Errors
    ///
    /// Returns [`LedgerError::Read`] or [`LedgerError::Corrupt`]; a corrupt record fails the
    /// whole listing.
    pub fn records(&self) -> Result<Vec<(u64, Record)>, LedgerError> {
        let _unretired = self.index();
        files::records(&self.root)
    }

    /// Folds every record into one entry per worker.
    ///
    /// # Errors
    ///
    /// Returns a read failure or [`LedgerError::Invariant`].
    pub fn entries(&self) -> Result<BTreeMap<WorkerId, WorkerLedgerEntry>, LedgerError> {
        let mut entries = BTreeMap::new();
        for (seq, record) in self.records()? {
            fold(&mut entries, seq, &record)?;
        }
        Ok(entries)
    }

    /// Lists every recorded claim in order.
    ///
    /// # Errors
    ///
    /// Returns a read failure.
    pub fn claims(&self) -> Result<Vec<ClaimRecord>, LedgerError> {
        Ok(self
            .records()?
            .iter()
            .filter_map(|(_, record)| ClaimRecord::of(record))
            .collect())
    }

    /// Returns the claim the ledger recorded for `operation`, if any.
    ///
    /// This is the durable record of an idempotent claim: the in-memory registry may evict
    /// a binding or start empty after a restart, and this lookup restores it.
    ///
    /// # Errors
    ///
    /// Answers from memory and does not fail today; a caller must still treat an error as an
    /// unanswered question rather than as an absent claim.
    pub fn claim_of(&self, operation: OperationId) -> Result<Option<ClaimRecord>, LedgerError> {
        Ok(self.index().claim_of(operation))
    }

    /// Returns whether `operation` claimed a worker whose records were since retired.
    ///
    /// Ask after [`Ledger::claim_of`] found nothing: such an operation was used, so it is not
    /// free to claim again even though its outcome is no longer known.
    #[must_use]
    pub fn is_retired(&self, operation: OperationId) -> bool {
        self.tombstones().contains(operation)
    }

    /// Returns the entry of the worker last assigned to `instance`, if one is on record.
    ///
    /// # Errors
    ///
    /// Returns [`LedgerError::Invariant`] once any record violated the state machine.
    pub(crate) fn assigned_to(
        &self,
        instance: InstanceId,
    ) -> Result<Option<WorkerLedgerEntry>, LedgerError> {
        self.index().assigned_to(instance)
    }

    /// Returns the entry of `worker` as its last record left it.
    ///
    /// # Errors
    ///
    /// Returns [`LedgerError::Invariant`] once any record violated the state machine.
    pub(crate) fn entry(&self, worker: WorkerId) -> Result<Option<WorkerLedgerEntry>, LedgerError> {
        self.index().entry(worker)
    }

    /// Returns whether any worker is still open.
    ///
    /// # Errors
    ///
    /// Returns [`LedgerError::Invariant`] once any record violated the state machine.
    pub(crate) fn has_nonterminal(&self) -> Result<bool, LedgerError> {
        self.index().has_nonterminal()
    }

    /// Records the shape behind `key` durably, before a worker of that key exists.
    pub(crate) fn remember_shape(
        &self,
        key: PoolKeyDigest,
        shape: &ValidShape,
    ) -> Result<(), LedgerError> {
        shapes::remember(&self.root, key, shape).map_err(|error| LedgerError::Open(error.kind()))
    }

    /// The shape behind `key`, or none when the build that served it recorded no shapes or the
    /// file cannot be read: one lost size is no reason to serve neither Instances nor volumes.
    pub(crate) fn shape_of(&self, key: PoolKeyDigest) -> Option<ValidShape> {
        shapes::of(&self.root, key).ok().flatten()
    }

    /// Retires the workers that no longer answer anything, once enough have gathered.
    ///
    /// The identities of their operations are durable before the intent, so no operation is ever
    /// neither answered nor refused.
    /// The intent names the workers and is durable before the first unlink, and a listing leaves
    /// out every record of a worker it names, so a crash part way through can never show half of
    /// a worker's history.
    /// A failure only leaves the records in place for a later pass.
    fn retire(&self, index: &mut Index) {
        let due = index.due(self.retained);
        if due.len() < RETIRE_BATCH || files::finish_retirement(&self.root).is_err() {
            return;
        }
        let buried = self.tombstones().bury(&self.root, &index.operations(&due));
        if buried.is_err() || files::intend_retirement(&self.root, &due).is_err() {
            return;
        }
        // This process owns the directory and indexed every record in it, so it knows the
        // records of these workers without reading the directory again as a restart has to.
        let sequences = index.sequences(&due);
        index.forget(&due);
        let _ = files::remove_retired(&self.root, sequences);
    }

    fn tombstones(&self) -> MutexGuard<'_, Tombstones> {
        self.tombstones
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn index(&self) -> MutexGuard<'_, Index> {
        self.index
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests;
