//! In-memory retained-checkpoint index and error mapping for runner checkpoint routes.

use std::{collections::HashMap, sync::Mutex};

use soma::{GenerationId, InstanceId, MachineShape, OciImage, OperationId};
use soma_local::CheckpointFailure;

use crate::runner::{
    ids::SandboxId,
    principal::{KeyRecord, Placement},
    public_wire::PlatformError,
};

use super::super::RunnerResponse;

/// Retained checkpoint metadata tracked by the runner so `DELETE /api/v1/checkpoints/{id}` and
/// `POST /api/v1/sandboxes/{id}/fork` can resolve checkpoints without extra client fields.
#[derive(Clone, Debug)]
pub(in crate::runner::service) struct RetainedCheckpoint {
    pub(in crate::runner::service) tenant_id: String,
    /// The project of the sandbox it was captured from, which outlives that sandbox's record.
    pub(in crate::runner::service) project_id: Option<String>,
    /// The scope entry that sandbox was placed in when its create named no project.
    pub(in crate::runner::service) scope_id: Option<String>,
    pub(in crate::runner::service) sandbox_id: SandboxId,
    pub(in crate::runner::service) instance_id: InstanceId,
    pub(in crate::runner::service) checkpoint_id: OperationId,
    pub(in crate::runner::service) state_digest: GenerationId,
    pub(in crate::runner::service) image: OciImage,
    pub(in crate::runner::service) shape: MachineShape,
}

/// The retained checkpoints, by the tenant that captured each and the id it gave it.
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

    fn lock(&self) -> std::sync::MutexGuard<'_, Named> {
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

fn key(tenant_id: &str, checkpoint_id: &str) -> (String, String) {
    (tenant_id.to_owned(), checkpoint_id.to_owned())
}

pub(super) fn checkpoint_not_found() -> RunnerResponse {
    RunnerResponse::platform(&PlatformError::new(
        404,
        "CHECKPOINT_NOT_FOUND",
        "checkpoint not found",
        false,
    ))
}

pub(super) fn checkpoint_error(failure: CheckpointFailure) -> RunnerResponse {
    let error = match failure {
        CheckpointFailure::NotFound => PlatformError::sandbox_not_found(),
        CheckpointFailure::Unsupported => PlatformError::new(
            409,
            "checkpoint_unsupported",
            "checkpoint capture is unavailable for this sandbox",
            false,
        ),
        CheckpointFailure::CaptureRefused => PlatformError::new(
            409,
            "checkpoint_refused",
            "the sandbox did not meet checkpoint capture requirements",
            false,
        ),
        // The named causes keep the status the collapsed refusal had (ADR 0093).
        CheckpointFailure::Paused => {
            PlatformError::new(409, "sandbox_paused", "the sandbox is paused", false)
        }
        CheckpointFailure::MemoryPlugged => PlatformError::new(
            409,
            "memory_plugged",
            "the guest kept memory added after boot",
            false,
        ),
        CheckpointFailure::VolumeNotAttached => PlatformError::new(
            409,
            "volume_not_attached",
            "the sandbox's durable volume is not attached",
            false,
        ),
        CheckpointFailure::Storage => PlatformError::new(
            503,
            "checkpoint_storage_unavailable",
            "the host did not confirm checkpoint publication",
            true,
        ),
        CheckpointFailure::Unconfirmed => PlatformError::new(
            503,
            "checkpoint_unconfirmed",
            "the host did not confirm the sandbox state",
            true,
        ),
    };
    RunnerResponse::platform(&error)
}

pub(super) fn discard_error(failure: CheckpointFailure) -> RunnerResponse {
    let error = match failure {
        CheckpointFailure::NotFound => return checkpoint_not_found(),
        CheckpointFailure::Unsupported => PlatformError::new(
            409,
            "checkpoint_discard_unsupported",
            "checkpoint storage is unavailable",
            false,
        ),
        CheckpointFailure::CaptureRefused => PlatformError::new(
            409,
            "checkpoint_identity_mismatch",
            "checkpoint receipt identity did not match",
            false,
        ),
        _ => PlatformError::new(
            503,
            "checkpoint_discard_unconfirmed",
            "the host did not confirm checkpoint removal",
            true,
        ),
    };
    RunnerResponse::platform(&error)
}

#[cfg(test)]
#[path = "tenants_tests.rs"]
mod tests;
