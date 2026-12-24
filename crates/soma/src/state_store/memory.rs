use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Condvar, Mutex},
};

use crate::{
    InstanceId, InstanceTurn, StateRecord, StateRevision, StateStore, StateStoreFailure,
    StateStoreFailureKind, StoredState,
};

/// A clone-shareable, process-local state store for tests and ephemeral development only.
#[derive(Clone, Default)]
pub struct MemoryStateStore {
    records: Arc<Mutex<Records>>,
    turns: Arc<Turns>,
}

#[derive(Default)]
struct Records {
    held: BTreeMap<InstanceId, StoredState>,
    /// The highest revision any released record had, which a new record starts above.
    released: Option<StateRevision>,
}

/// The Instances someone holds the turn for, and the signal that one was given back.
#[derive(Default)]
struct Turns {
    held: Mutex<BTreeSet<InstanceId>>,
    returned: Condvar,
}

struct HeldTurn {
    turns: Arc<Turns>,
    instance_id: InstanceId,
}

impl Drop for HeldTurn {
    fn drop(&mut self) {
        let mut held = self
            .turns
            .held
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        held.remove(&self.instance_id);
        drop(held);
        self.turns.returned.notify_all();
    }
}

impl MemoryStateStore {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

impl StateStore for MemoryStateStore {
    fn create(
        &mut self,
        instance_id: &InstanceId,
        record: StateRecord,
    ) -> Result<StateRevision, StateStoreFailure> {
        let mut records = self.records.lock().map_err(|_| unavailable())?;
        if records.held.contains_key(instance_id) {
            return Err(conflict());
        }
        let first = match records.released {
            Some(released) => released.next()?,
            None => StateRevision::INITIAL,
        };
        records
            .held
            .insert(instance_id.clone(), StoredState::new(first, record));
        Ok(first)
    }

    fn load(&mut self, instance_id: &InstanceId) -> Result<Option<StoredState>, StateStoreFailure> {
        self.records
            .lock()
            .map_err(|_| unavailable())
            .map(|records| records.held.get(instance_id).cloned())
    }

    fn compare_exchange(
        &mut self,
        instance_id: &InstanceId,
        expected: StateRevision,
        replacement: StateRecord,
    ) -> Result<StateRevision, StateStoreFailure> {
        let mut records = self.records.lock().map_err(|_| unavailable())?;
        let current = records.held.get_mut(instance_id).ok_or_else(conflict)?;
        if current.revision() != expected {
            return Err(conflict());
        }
        let revision = expected.next()?;
        *current = StoredState::new(revision, replacement);
        Ok(revision)
    }

    fn release(
        &mut self,
        instance_id: &InstanceId,
        expected: StateRevision,
    ) -> Result<(), StateStoreFailure> {
        let mut records = self.records.lock().map_err(|_| unavailable())?;
        match records.held.get(instance_id) {
            Some(current) if current.revision() == expected => {
                records.held.remove(instance_id);
                records.released = records.released.max(Some(expected));
                Ok(())
            }
            _ => Err(conflict()),
        }
    }

    fn list(&mut self) -> Result<Vec<InstanceId>, StateStoreFailure> {
        self.records
            .lock()
            .map_err(|_| unavailable())
            .map(|records| records.held.keys().cloned().collect())
    }

    fn turn(&self, instance_id: &InstanceId) -> Result<InstanceTurn, StateStoreFailure> {
        let held = self.turns.held.lock().map_err(|_| unavailable())?;
        let mut held = self
            .turns
            .returned
            .wait_while(held, |held| held.contains(instance_id))
            .map_err(|_| unavailable())?;
        held.insert(instance_id.clone());
        Ok(InstanceTurn::new(HeldTurn {
            turns: Arc::clone(&self.turns),
            instance_id: instance_id.clone(),
        }))
    }

    fn turn_within(
        &self,
        instance_id: &InstanceId,
        wait: std::time::Duration,
    ) -> Result<Option<InstanceTurn>, StateStoreFailure> {
        let held = self.turns.held.lock().map_err(|_| unavailable())?;
        let (mut held, _timed_out) = self
            .turns
            .returned
            .wait_timeout_while(held, wait, |held| held.contains(instance_id))
            .map_err(|_| unavailable())?;
        if held.contains(instance_id) {
            return Ok(None);
        }
        held.insert(instance_id.clone());
        Ok(Some(InstanceTurn::new(HeldTurn {
            turns: Arc::clone(&self.turns),
            instance_id: instance_id.clone(),
        })))
    }
}

const fn conflict() -> StateStoreFailure {
    StateStoreFailure::new(StateStoreFailureKind::Conflict)
}

const fn unavailable() -> StateStoreFailure {
    StateStoreFailure::new(StateStoreFailureKind::Unavailable)
}
