//! What a tenant keeps on this runner's host, and the refusal of a capture its plan has no room
//! for (ADR 0119).

use serde::Serialize;
use soma::OperationId;
use soma_local::{CheckpointReceipt, CheckpointsOf, KeptCheckpoint, TenantCheckpointFailure};

use crate::{
    facade::SandboxFacade,
    runner::{
        ids::SandboxId,
        keys::{Principal, Projects},
        public_wire::{self, PlatformError},
    },
    tenant_storage,
};

use super::{
    super::{
        Runner, RunnerResponse, Timing, length::unread_answers, plan::exceeded, routing::Route,
    },
    refusal::checkpoint_error,
};

#[derive(Serialize)]
struct Listed<'a> {
    checkpoints: Vec<ListedCheckpoint<'a>>,
    count: usize,
    disk_bytes: u64,
    ok: bool,
    operation: &'static str,
}

#[derive(Serialize)]
struct ListedCheckpoint<'a> {
    checkpoint_id: &'a OperationId,
    disk_bytes: u64,
    id: &'a OperationId,
    requested: bool,
    result: &'a CheckpointReceipt,
    sandbox_id: String,
}

/// What a checkpoint just captured takes on the disk, when the host can say.
pub(super) fn disk_bytes(
    facade: &(dyn SandboxFacade + '_),
    receipt: &CheckpointReceipt,
) -> Option<u64> {
    let kept = tenant_storage::kept(facade, CheckpointsOf::Instance(&receipt.instance_id));
    kept.ok()?
        .into_iter()
        .find(|kept| kept.receipt.checkpoint_id == receipt.checkpoint_id)
        .map(|kept| kept.disk_bytes)
}

pub(super) fn capture_error(failure: TenantCheckpointFailure) -> RunnerResponse {
    let error = match failure {
        TenantCheckpointFailure::TooMany(limit) => exceeded(
            "checkpoints",
            limit,
            &format!("your plan allows {limit} checkpoints on one host; delete one first"),
        ),
        TenantCheckpointFailure::TooLarge(limit) => exceeded(
            "checkpoint_bytes",
            limit,
            &format!("your plan allows {limit} bytes of checkpoints on one host; delete one first"),
        ),
        TenantCheckpointFailure::Capture(failure) => return checkpoint_error(failure),
    };
    RunnerResponse::platform(&error)
}

impl Runner {
    /// `GET /api/v1/checkpoints`: every checkpoint of the key's tenant on this host.
    pub(in crate::runner::service) async fn list_checkpoints(
        &self,
        principal: &Principal,
        timing: &mut Timing,
    ) -> RunnerResponse {
        let tenant = principal.key.tenant_id.clone();
        let unread = self.owing(&tenant, Route::ListCheckpoints.length());
        // Looked at again now that a facade is here, as the list of sandboxes is.
        let list = move |facade: &mut dyn SandboxFacade| {
            (!unread.full()).then(|| tenant_storage::kept(facade, CheckpointsOf::Tenant(&tenant)))
        };
        let kept = match self.backend.call(list).await {
            Ok((None, call)) => {
                timing.call = call;
                return RunnerResponse::platform(&unread_answers());
            }
            Ok((Some(Ok(kept)), call)) => {
                timing.call = call;
                kept
            }
            Ok((Some(Err(_)), call)) => {
                timing.call = call;
                return RunnerResponse::platform(&PlatformError::new(
                    503,
                    "checkpoint_storage_unavailable",
                    "the host could not read its published checkpoints",
                    true,
                ));
            }
            Err(_busy) => return RunnerResponse::runtime_busy(),
        };
        let checkpoints: Vec<_> = kept
            .iter()
            .filter(|kept| self.answers_to(principal, kept))
            .filter_map(|kept| {
                Some(ListedCheckpoint {
                    checkpoint_id: &kept.receipt.checkpoint_id,
                    disk_bytes: kept.disk_bytes,
                    id: &kept.receipt.checkpoint_id,
                    requested: kept.tenant_requested,
                    result: &kept.receipt,
                    sandbox_id: SandboxId::from_instance_id(&kept.receipt.instance_id)?
                        .as_str()
                        .to_owned(),
                })
            })
            .collect();
        let encoded = public_wire::encode(&Listed {
            count: checkpoints.len(),
            disk_bytes: checkpoints.iter().map(|listed| listed.disk_bytes).sum(),
            checkpoints,
            ok: true,
            operation: "checkpoint.list",
        });
        RunnerResponse::new(200, encoded)
    }

    /// Whether a key of the checkpoint's tenant may see it. A key limited to projects sees only
    /// one this runner knows the project of.
    fn answers_to(&self, principal: &Principal, kept: &KeptCheckpoint) -> bool {
        let receipt = &kept.receipt;
        let key = &principal.key;
        self.checkpoints
            .get(
                &key.tenant_id,
                Some(&receipt.instance_id),
                receipt.checkpoint_id.as_str(),
            )
            .map_or(key.projects == Projects::All, |entry| entry.answers_to(key))
    }
}

#[cfg(test)]
mod tests;
