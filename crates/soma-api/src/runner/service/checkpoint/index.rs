//! The runner's in-memory index of the checkpoints its tenants retain.

use std::{collections::HashMap, sync::Mutex};

use soma::{GenerationId, InstanceId, OciImage, OperationId};

use crate::runner::principal::{KeyRecord, Placement};

/// Retained checkpoint metadata tracked by the runner so `DELETE /api/v1/checkpoints/{id}` and
/// `POST /api/v1/sandboxes/{id}/fork` can resolve checkpoints without extra client fields.
#[derive(Clone, Debug)]
pub(in crate::runner::service) struct RetainedCheckpoint {
    pub(in crate::runner::service) tenant_id: String,
    /// The project of the sandbox it was captured from, which outlives that sandbox's record.
    pub(in crate::runner::service) project_id: Option<String>,
    /// The scope entry that sandbox was placed in when its create named no project.
    pub(in crate::runner::service) scope_id: Option<String>,
    pub(in crate::runner::service) instance_id: InstanceId,
    pub(in crate::runner::service) checkpoint_id: OperationId,
    pub(in crate::runner::service) state_digest: GenerationId,
    /// The image that sandbox was launched from, when this process launched it.
    ///
    /// Its shape is not kept here: the host's durable record holds it, and a fork reads it there.
    pub(in crate::runner::service) image: Option<OciImage>,
}

/// The retained checkpoints, by the tenant that captured each and the id it gave it.
///
/// It is a cache of what the host's checkpoint store holds, kept for the fields a caller would
/// otherwise have to restate. A capture adds to it, a delete through the runner takes away, a
/// recovery reads back the checkpoints of the sandboxes it adopts, and a periodic pass drops the
/// entries whose checkpoint the host no longer holds (see `reconcile`).
///
/// A checkpoint id is the caller's own `operation_id`, so two tenants may choose the same one,
/// and one tenant may give it to checkpoints of two of its sandboxes. An entry is therefore
/// found only under its own tenant, and among that tenant's by the sandbox it was captured
/// from: no caller's id can replace, hide or remove an entry another tenant captured.
#[derive(Debug, Default)]
pub(in crate::runner::service) struct CheckpointIndex {
    entries: Mutex<Named>,
}

/// Each tenant's checkpoints under each id it chose: one per sandbox it captured under it.
type Named = HashMap<(String, String), Vec<RetainedCheckpoint>>;

impl RetainedCheckpoint {
    /// Whether the key may use this checkpoint: its own tenant's, from an entry of its scope.
    pub(in crate::runner::service) fn answers_to(&self, key: &KeyRecord) -> bool {
        self.tenant_id == key.tenant_id && key.projects.reaches(self.placement().scope())
    }

    /// Where the sandbox it was captured from was recorded.
    pub(in crate::runner::service) fn placement(&self) -> Placement {
        Placement {
            project_id: self.project_id.clone(),
            scope_id: self.scope_id.clone(),
        }
    }
}

impl CheckpointIndex {
    /// Records `entry`, in place of an earlier capture of the same sandbox under the same id.
    pub(in crate::runner::service) fn insert(&self, entry: RetainedCheckpoint) {
        let key = key(&entry.tenant_id, entry.checkpoint_id.as_str());
        let mut entries = self.lock();
        let named = entries.entry(key).or_default();
        named.retain(|held| held.instance_id != entry.instance_id);
        named.push(entry);
    }

    /// The checkpoint `tenant_id` captured as `checkpoint_id`, of `instance` when one is named.
    ///
    /// With no sandbox named, an id the tenant gave to checkpoints of several sandboxes names
    /// none of them: the caller is asked to say which, as for a checkpoint the index lacks.
    pub(in crate::runner::service) fn get(
        &self,
        tenant_id: &str,
        instance: Option<&InstanceId>,
        checkpoint_id: &str,
    ) -> Option<RetainedCheckpoint> {
        let entries = self.lock();
        let mut named = entries
            .get(&key(tenant_id, checkpoint_id))?
            .iter()
            .filter(|held| instance.is_none_or(|instance| held.instance_id == *instance));
        let found = named.next()?;
        named.next().is_none().then(|| found.clone())
    }

    /// Forgets the checkpoint `tenant_id` captured of `instance` as `checkpoint_id`.
    pub(in crate::runner::service) fn remove(
        &self,
        tenant_id: &str,
        instance: &InstanceId,
        checkpoint_id: &str,
    ) {
        let key = key(tenant_id, checkpoint_id);
        let mut entries = self.lock();
        if let Some(named) = entries.get_mut(&key) {
            named.retain(|held| held.instance_id != *instance);
            if named.is_empty() {
                entries.remove(&key);
            }
        }
    }

    /// Records `entry` unless the tenant already holds one of that sandbox under that id.
    ///
    /// For a checkpoint read back from the host: the entry a capture recorded knows more of
    /// where its sandbox was placed than a recovery does, and is never replaced by one.
    pub(in crate::runner::service) fn adopt(&self, entry: RetainedCheckpoint) {
        let key = key(&entry.tenant_id, entry.checkpoint_id.as_str());
        let mut entries = self.lock();
        let named = entries.entry(key).or_default();
        if named
            .iter()
            .all(|held| held.instance_id != entry.instance_id)
        {
            named.push(entry);
        }
    }

    /// Every entry held now, for a pass that checks each against what the host still holds.
    pub(in crate::runner::service) fn held(&self) -> Vec<RetainedCheckpoint> {
        self.lock().values().flatten().cloned().collect()
    }

    /// Forgets `seen` if it is still the entry on record, with the state digest it was seen
    /// with: a capture that replaced it meanwhile is a newer checkpoint, and is kept.
    pub(in crate::runner::service) fn forget(&self, seen: &RetainedCheckpoint) {
        let key = key(&seen.tenant_id, seen.checkpoint_id.as_str());
        let mut entries = self.lock();
        if let Some(named) = entries.get_mut(&key) {
            named.retain(|held| {
                held.instance_id != seen.instance_id || held.state_digest != seen.state_digest
            });
            if named.is_empty() {
                entries.remove(&key);
            }
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Named> {
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

fn key(tenant_id: &str, checkpoint_id: &str) -> (String, String) {
    (tenant_id.to_owned(), checkpoint_id.to_owned())
}

#[cfg(test)]
#[path = "tenants_tests.rs"]
mod tests;
