use std::{error::Error, fmt};

use crate::InstanceId;

mod memory;

pub use memory::MemoryStateStore;

pub const MAX_STATE_RECORD_BYTES: usize = 256 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StateStoreFailureKind {
    InvalidRecord,
    Conflict,
    Unavailable,
    Corrupt,
    UnsupportedVersion,
    CapacityExceeded,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StateStoreFailure {
    kind: StateStoreFailureKind,
}

impl StateStoreFailure {
    #[must_use]
    pub const fn new(kind: StateStoreFailureKind) -> Self {
        Self { kind }
    }

    #[must_use]
    pub const fn kind(self) -> StateStoreFailureKind {
        self.kind
    }
}

impl fmt::Display for StateStoreFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("durable machine state operation failed")
    }
}

impl Error for StateStoreFailure {}

#[derive(Clone, PartialEq, Eq)]
pub struct StateRecord(Vec<u8>);

impl StateRecord {
    /// Creates a bounded opaque state document.
    ///
    /// # Errors
    ///
    /// Returns an invalid-record failure when the document is empty or exceeds
    /// [`MAX_STATE_RECORD_BYTES`]. Its internal schema is validated separately by the facade.
    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self, StateStoreFailure> {
        if bytes.is_empty() || bytes.len() > MAX_STATE_RECORD_BYTES {
            return Err(StateStoreFailure::new(StateStoreFailureKind::InvalidRecord));
        }
        Ok(Self(bytes))
    }

    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}

impl fmt::Debug for StateRecord {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("StateRecord")
            .field("bytes", &self.0.len())
            .finish()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct StateRevision(u64);

impl StateRevision {
    /// The lowest revision. A store starts a key here only while it has released none.
    pub const INITIAL: Self = Self(1);

    /// Creates a nonzero store revision.
    ///
    /// # Errors
    ///
    /// Returns an invalid-record failure for zero, which is never a committed revision.
    pub const fn new(value: u64) -> Result<Self, StateStoreFailure> {
        if value == 0 {
            return Err(StateStoreFailure::new(StateStoreFailureKind::InvalidRecord));
        }
        Ok(Self(value))
    }

    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }

    pub(crate) fn next(self) -> Result<Self, StateStoreFailure> {
        self.0
            .checked_add(1)
            .map(Self)
            .ok_or_else(|| StateStoreFailure::new(StateStoreFailureKind::CapacityExceeded))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredState {
    revision: StateRevision,
    record: StateRecord,
}

impl StoredState {
    #[must_use]
    pub const fn new(revision: StateRevision, record: StateRecord) -> Self {
        Self { revision, record }
    }

    #[must_use]
    pub const fn revision(&self) -> StateRevision {
        self.revision
    }

    #[must_use]
    pub const fn record(&self) -> &StateRecord {
        &self.record
    }
}

/// Atomically stores bounded, facade-owned lifecycle documents by exact Instance ID.
///
/// Implementations must make `create` exclusive and `compare_exchange` atomic across all
/// processes sharing the store. The opaque record must be returned byte-for-byte.
pub trait StateStore: Send {
    /// Creates the first revision when the Instance ID is absent.
    ///
    /// The revision is one no earlier, released record of the Instance ID had. The engine writes
    /// against revisions it read without the Instance turn, so a revision used twice would let a
    /// write that read the released record land on the new one.
    ///
    /// # Errors
    ///
    /// Returns `Conflict` when the key exists, or another typed storage failure.
    fn create(
        &mut self,
        instance_id: &InstanceId,
        record: StateRecord,
    ) -> Result<StateRevision, StateStoreFailure>;

    /// Loads the current document and revision without inventing missing state.
    ///
    /// # Errors
    ///
    /// Returns a typed failure when the store cannot safely read the key.
    fn load(&mut self, instance_id: &InstanceId) -> Result<Option<StoredState>, StateStoreFailure>;

    /// Replaces a document only when the durable revision equals `expected`.
    ///
    /// # Errors
    ///
    /// Returns `Conflict` for a stale revision, or another typed storage failure.
    fn compare_exchange(
        &mut self,
        instance_id: &InstanceId,
        expected: StateRevision,
        replacement: StateRecord,
    ) -> Result<StateRevision, StateStoreFailure>;

    /// Removes a document only when the durable revision equals `expected`, so the Instance ID
    /// reads as absent afterwards and may be created again.
    ///
    /// The store does not judge which records may go: the facade releases only a terminal one,
    /// whose machine is already cleaned up (ADR 0055). The revision check is what stops a release
    /// that judged one document from removing a newer one written since.
    ///
    /// # Errors
    ///
    /// Returns `Conflict` when the key is absent or its revision is not `expected`, or another
    /// typed storage failure.
    fn release(
        &mut self,
        instance_id: &InstanceId,
        expected: StateRevision,
    ) -> Result<(), StateStoreFailure>;

    /// Reports every Instance ID this store currently holds a record for.
    ///
    /// The identities are returned rather than the documents, because a caller enumerating the
    /// store still has to read each record under its own lock to see a consistent one, and
    /// returning documents here would hand back a set assembled from many different moments.
    ///
    /// This is not a snapshot. A record created or released while the enumeration is running may
    /// or may not appear, so a caller that must not report a released Instance reads each one
    /// back before it does.
    ///
    /// # Errors
    ///
    /// Returns a typed failure when the store cannot safely enumerate its records. A store that
    /// found a name it cannot account for reports `Corrupt` rather than omitting it, because an
    /// omission would be indistinguishable from an Instance that does not exist.
    fn list(&mut self) -> Result<Vec<InstanceId>, StateStoreFailure>;

    /// Waits for, then holds, the one turn at addressing `instance_id`'s machine.
    ///
    /// The turn is exclusive across every process sharing the store, and it ends when the
    /// returned value is dropped or its holder dies. The engine holds it for a whole launch,
    /// command, filesystem or terminal operation, so a Launching or Executing record it reads
    /// while holding the turn was left by a holder that is gone, never by one still running
    /// (SOMA#243).
    ///
    /// # Errors
    ///
    /// Returns a typed failure when the store cannot take the turn at all.
    fn turn(&self, instance_id: &InstanceId) -> Result<InstanceTurn, StateStoreFailure>;

    /// Takes the turn like [`Self::turn`], but gives up once it has waited `wait` for it.
    ///
    /// `None` says another caller still held the turn when the wait ended, so nothing was taken
    /// and the machine was not addressed. A zero `wait` asks once and does not wait at all.
    ///
    /// A store that cannot bound the wait keeps this default, which waits as `turn` does and
    /// never answers `None`; a caller that needs the bound uses a store that overrides it.
    ///
    /// # Errors
    ///
    /// Returns a typed failure when the store cannot take the turn at all.
    fn turn_within(
        &self,
        instance_id: &InstanceId,
        _wait: std::time::Duration,
    ) -> Result<Option<InstanceTurn>, StateStoreFailure> {
        self.turn(instance_id).map(Some)
    }
}

/// One caller's turn at addressing an Instance's machine, held until it is dropped.
#[must_use = "the turn ends as soon as this is dropped"]
pub struct InstanceTurn {
    _held: Box<dyn Send>,
}

impl InstanceTurn {
    /// Wraps whatever keeps the turn held: the turn ends when `held` is dropped.
    pub fn new(held: impl Send + 'static) -> Self {
        Self {
            _held: Box::new(held),
        }
    }
}

impl fmt::Debug for InstanceTurn {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("InstanceTurn")
    }
}
