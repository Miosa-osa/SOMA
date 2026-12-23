//! In-memory retained-checkpoint index and error mapping for runner checkpoint routes.

use std::{collections::HashMap, sync::Mutex};

use soma::{GenerationId, InstanceId, MachineShape, OciImage, OperationId};
use soma_local::CheckpointFailure;

use crate::runner::{ids::SandboxId, principal::KeyRecord, public_wire::PlatformError};

use super::super::RunnerResponse;

/// Retained checkpoint metadata tracked by the runner so `DELETE /api/v1/checkpoints/{id}` and
/// `POST /api/v1/sandboxes/{id}/fork` can resolve checkpoints without extra client fields.
#[derive(Clone, Debug)]
pub(in crate::runner::service) struct RetainedCheckpoint {
    pub(in crate::runner::service) tenant_id: String,
    /// The project of the sandbox it was captured from, which outlives that sandbox's record.
    pub(in crate::runner::service) project_id: Option<String>,
    pub(in crate::runner::service) sandbox_id: SandboxId,
    pub(in crate::runner::service) instance_id: InstanceId,
    pub(in crate::runner::service) checkpoint_id: OperationId,
    pub(in crate::runner::service) state_digest: GenerationId,
    pub(in crate::runner::service) image: OciImage,
    pub(in crate::runner::service) shape: MachineShape,
}

#[derive(Debug, Default)]
pub(in crate::runner::service) struct CheckpointIndex {
    entries: Mutex<HashMap<String, RetainedCheckpoint>>,
}

impl RetainedCheckpoint {
    /// Whether the key may use this checkpoint: its own tenant's, from a project in its scope.
    pub(in crate::runner::service) fn answers_to(&self, key: &KeyRecord) -> bool {
        self.tenant_id == key.tenant_id && key.projects.allows(self.project_id.as_deref())
    }
}

impl CheckpointIndex {
    pub(in crate::runner::service) fn insert(&self, entry: RetainedCheckpoint) {
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(entry.checkpoint_id.as_str().to_owned(), entry);
    }

    pub(in crate::runner::service) fn get(
        &self,
        checkpoint_id: &str,
    ) -> Option<RetainedCheckpoint> {
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(checkpoint_id)
            .cloned()
    }

    pub(in crate::runner::service) fn remove(&self, checkpoint_id: &str) {
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(checkpoint_id);
    }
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
