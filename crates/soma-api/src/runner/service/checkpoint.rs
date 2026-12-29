//! First-class runner routes for creating, listing and deleting sandbox checkpoints:
//! `POST /api/v1/sandboxes/{id}/checkpoints`, `GET /api/v1/checkpoints` and `DELETE /api/v1/checkpoints/{id}`.

mod delete;
mod index;
mod kept;
mod reconcile;
mod refusal;
#[cfg(test)]
mod route_tests;

use std::sync::Arc;

use serde::Serialize;
use soma::{CheckpointGuest, GenerationId, InstanceId, OperationId};
use soma_local::{CheckpointFailure, CheckpointReceipt, TenantCheckpointFailure};

use crate::{
    admission::TurnUse,
    handler::checkpoint::guest::FlushTimeout,
    runner::{
        keys::Principal,
        public_wire::{self, PlatformError},
    },
    tenant_storage,
    wire::operation_id,
};

use super::{Runner, RunnerResponse, Timing, forward::unavailable};
pub(super) use index::{CheckpointIndex, RetainedCheckpoint};
use refusal::discard_error;

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct CheckpointBody {
    operation_id: OperationId,
    #[serde(default)]
    flush_timeout_ms: Option<FlushTimeout>,
}

#[derive(Serialize)]
struct CheckpointResponse<'a> {
    checkpoint_id: &'a OperationId,
    /// What it takes on the disk now; absent when the host cannot say.
    #[serde(skip_serializing_if = "Option::is_none")]
    disk_bytes: Option<u64>,
    /// Beside the receipt and not in it, because a caller here states no version and may hold
    /// the receipt to the members it knows.
    guest: CheckpointGuest,
    id: &'a OperationId,
    ok: bool,
    operation: &'static str,
    result: &'a CheckpointReceipt,
    sandbox_id: &'a str,
}

#[derive(Serialize)]
struct DeletedResult<'a> {
    checkpoint_id: &'a OperationId,
    instance_id: &'a InstanceId,
    state: &'static str,
}

#[derive(Serialize)]
struct DeleteCheckpointResponse<'a> {
    checkpoint_id: &'a OperationId,
    deleted: bool,
    id: &'a OperationId,
    ok: bool,
    operation: &'static str,
    result: DeletedResult<'a>,
    state: &'static str,
}

impl Runner {
    /// `POST /api/v1/sandboxes/{id}/checkpoints`: captures a checkpoint directly on the runner.
    pub(super) async fn checkpoint(
        &self,
        principal: &Principal,
        raw_id: &str,
        body: &[u8],
        timing: &mut Timing,
    ) -> RunnerResponse {
        let id = match self.addressed(raw_id) {
            Ok(id) => id,
            Err(response) => return *response,
        };
        let waited = match self.wait_for_launch(&id, principal).await {
            Ok(waited) => waited,
            Err(response) => return *response,
        };
        timing.wait = waited;
        let held = match self.sandboxes.hold(&id, principal) {
            Ok(held) => held,
            Err(refused) => return unavailable(&refused),
        };
        let (op_id, flush_millis) = if body.iter().all(u8::is_ascii_whitespace) {
            let Ok(minted) = operation_id(None) else {
                return RunnerResponse::runtime_busy();
            };
            (minted, None)
        } else {
            let Ok(parsed) = serde_json::from_slice::<CheckpointBody>(body) else {
                return RunnerResponse::platform(&PlatformError::invalid_param(
                    "operation_id",
                    "expected operation_id, with flush_timeout_ms from 1 to 300000 if any, or an \
                     empty body",
                ));
            };
            let flush = parsed.flush_timeout_ms.map(FlushTimeout::millis);
            (parsed.operation_id, flush)
        };
        let Some(instance_id) = id.instance_id() else {
            return RunnerResponse::platform(&PlatformError::sandbox_not_found());
        };
        // A checkpoint asks the machine's host, behind whatever command it is running.
        let placed = held.owner.placement();
        let image = self.sandboxes.image_of(&id);
        let backend = match self.admitted_holding(principal, held, &instance_id, TurnUse::Work) {
            Ok(backend) => backend,
            Err(refused) => return *refused,
        };
        let tenant_id = principal.key.tenant_id.clone();
        let limits = principal.tenant.policy.plan.checkpoints();
        let index = Arc::clone(&self.checkpoints);
        // Indexed by the capture itself: one whose client went away is published all the same.
        let result = backend
            .call(move |facade| {
                let receipt = tenant_storage::capture_for(
                    facade,
                    &tenant_id,
                    limits,
                    &instance_id,
                    &op_id,
                    flush_millis,
                )?;
                let disk_bytes = kept::disk_bytes(facade, &receipt);
                let guest = facade.checkpoint_guest(&receipt);
                facade.record_checkpoint_tenants(&|sandbox| {
                    (sandbox == &instance_id).then(|| tenant_id.clone())
                });
                if let Ok(state_digest) = GenerationId::new(receipt.state_digest.clone()) {
                    index.insert(RetainedCheckpoint {
                        tenant_id,
                        project_id: placed.project_id,
                        scope_id: placed.scope_id,
                        instance_id,
                        checkpoint_id: receipt.checkpoint_id.clone(),
                        state_digest,
                        image,
                    });
                }
                Ok::<_, TenantCheckpointFailure>((receipt, disk_bytes, guest))
            })
            .await;
        match result {
            Ok((Ok((receipt, disk_bytes, guest)), call)) => {
                timing.call = call;
                let encoded = public_wire::encode(&CheckpointResponse {
                    checkpoint_id: &receipt.checkpoint_id,
                    disk_bytes,
                    guest,
                    id: &receipt.checkpoint_id,
                    ok: true,
                    operation: "sandbox.checkpoint",
                    result: &receipt,
                    sandbox_id: id.as_str(),
                });
                RunnerResponse::new(200, encoded)
            }
            Ok((Err(failure), call)) => {
                timing.call = call;
                kept::capture_error(failure)
            }
            Err(_busy) => RunnerResponse::runtime_busy(),
        }
    }

    /// `DELETE /api/v1/checkpoints/{checkpoint_id}` (and
    /// `DELETE /api/v1/sandboxes/{id}/checkpoints/{checkpoint_id}`).
    pub(super) async fn delete_checkpoint(
        &self,
        principal: &Principal,
        raw_checkpoint_id: &str,
        raw_sandbox_id: Option<&str>,
        body: &[u8],
        timing: &mut Timing,
    ) -> RunnerResponse {
        // A route that names a sandbox is its runner's to answer. Another runner's is `421`
        // before anything is looked up here: this runner's index holds no checkpoint of it, and
        // answering from that would tell the caller a checkpoint its owner still keeps is gone.
        let named = match raw_sandbox_id.map(|raw| self.addressed(raw)).transpose() {
            Ok(named) => named,
            Err(response) => return *response,
        };
        let Ok(checkpoint_id) = OperationId::new(raw_checkpoint_id) else {
            return RunnerResponse::platform(&PlatformError::invalid_param(
                "checkpoint_id",
                "expected a valid checkpoint id",
            ));
        };
        let (instance_id, state_digest) = match self
            .resolve_checkpoint_for_delete(principal, &checkpoint_id, named.as_ref(), body)
            .await
        {
            Ok(target) => target,
            Err(response) => return *response,
        };
        let (target, discarded) = (instance_id.clone(), checkpoint_id.clone());
        let tenant_id = principal.key.tenant_id.clone();
        let index = Arc::clone(&self.checkpoints);
        let outcome = self
            .backend
            .call(move |facade| {
                facade.discard_checkpoint(&target, &discarded, &state_digest)?;
                index.remove(&tenant_id, &target, discarded.as_str());
                Ok::<_, CheckpointFailure>(())
            })
            .await;
        match outcome {
            Ok((Ok(()), call)) => {
                timing.call = call;
                let encoded = public_wire::encode(&DeleteCheckpointResponse {
                    checkpoint_id: &checkpoint_id,
                    deleted: true,
                    id: &checkpoint_id,
                    ok: true,
                    operation: "sandbox.checkpoint.discard",
                    result: DeletedResult {
                        checkpoint_id: &checkpoint_id,
                        instance_id: &instance_id,
                        state: "absent",
                    },
                    state: "absent",
                });
                RunnerResponse::new(200, encoded)
            }
            Ok((Err(failure), call)) => {
                timing.call = call;
                discard_error(failure)
            }
            Err(_busy) => RunnerResponse::runtime_busy(),
        }
    }
}
