//! First-class runner routes for creating and deleting sandbox checkpoints:
//! `POST /api/v1/sandboxes/{id}/checkpoints` and `DELETE /api/v1/checkpoints/{id}`.

mod index;

use serde::Serialize;
use soma::{GenerationId, InstanceId, MachineName, OperationId};
use soma_local::CheckpointReceipt;

use crate::{
    admission::TurnUse,
    runner::{
        ids::SandboxId,
        keys::Principal,
        public_wire::{self, PlatformError},
        sandboxes::Reach,
    },
    wire::operation_id,
};

use super::{Runner, RunnerResponse, TENANT_LABEL_PREFIX, Timing, forward::unavailable};
pub(super) use index::{CheckpointIndex, RetainedCheckpoint};
use index::{checkpoint_error, checkpoint_not_found, discard_error};

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct CheckpointBody {
    operation_id: OperationId,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct DeleteCheckpointBody {
    sandbox_id: Option<String>,
    state_digest: Option<GenerationId>,
}

#[derive(Serialize)]
struct CheckpointResponse<'a> {
    checkpoint_id: &'a OperationId,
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
        let op_id = if body.iter().all(u8::is_ascii_whitespace) {
            let Ok(minted) = operation_id(None) else {
                return RunnerResponse::runtime_busy();
            };
            minted
        } else {
            let Ok(parsed) = serde_json::from_slice::<CheckpointBody>(body) else {
                return RunnerResponse::platform(&PlatformError::invalid_param(
                    "operation_id",
                    "expected operation_id or an empty body",
                ));
            };
            parsed.operation_id
        };
        let Some(instance_id) = id.instance_id() else {
            return RunnerResponse::platform(&PlatformError::sandbox_not_found());
        };
        // A checkpoint asks the machine's host, behind whatever command it is running.
        let backend = match self.admitted(principal, &instance_id, TurnUse::Work) {
            Ok(backend) => backend,
            Err(refused) => return *refused,
        };
        let target = instance_id.clone();
        let operation = op_id.clone();
        let result = backend
            .call(move |facade| facade.checkpoint(&target, &operation))
            .await;
        match result {
            Ok((Ok(receipt), call)) => {
                timing.call = call;
                if let Ok(state_digest) = GenerationId::new(receipt.state_digest.clone()) {
                    self.checkpoints.insert(RetainedCheckpoint {
                        tenant_id: principal.key.tenant_id.clone(),
                        project_id: held.owner.project_id.clone(),
                        scope_id: held.owner.scope_id.clone(),
                        sandbox_id: id.clone(),
                        instance_id,
                        checkpoint_id: receipt.checkpoint_id.clone(),
                        state_digest,
                        image: self.image.clone(),
                        shape: self.config.launch.shape.clone(),
                    });
                }
                let encoded = public_wire::encode(&CheckpointResponse {
                    checkpoint_id: &receipt.checkpoint_id,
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
                checkpoint_error(failure)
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
        let Ok(checkpoint_id) = OperationId::new(raw_checkpoint_id) else {
            return RunnerResponse::platform(&PlatformError::invalid_param(
                "checkpoint_id",
                "expected a valid checkpoint id",
            ));
        };
        let (instance_id, state_digest) = match self
            .resolve_checkpoint_for_delete(principal, &checkpoint_id, raw_sandbox_id, body)
            .await
        {
            Ok(target) => target,
            Err(response) => return *response,
        };
        let target = instance_id.clone();
        let ckpt = checkpoint_id.clone();
        let digest = state_digest.clone();
        let outcome = self
            .backend
            .call(move |facade| facade.discard_checkpoint(&target, &ckpt, &digest))
            .await;
        match outcome {
            Ok((Ok(()), call)) => {
                timing.call = call;
                self.checkpoints.remove(
                    &principal.key.tenant_id,
                    &instance_id,
                    checkpoint_id.as_str(),
                );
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

    async fn resolve_checkpoint_for_delete(
        &self,
        principal: &Principal,
        checkpoint_id: &OperationId,
        raw_sandbox_id: Option<&str>,
        body: &[u8],
    ) -> Result<(InstanceId, GenerationId), Box<RunnerResponse>> {
        // Only this tenant's own entries are looked at. Another tenant that gave a checkpoint
        // the same id leaves this lookup as it would be without it, and so falls through to
        // the body below instead of answering for a checkpoint that is not its own.
        let named = raw_sandbox_id
            .and_then(SandboxId::parse)
            .and_then(|sandbox| sandbox.instance_id());
        let tenant = &principal.key.tenant_id;
        if let Some(entry) = self
            .checkpoints
            .get(tenant, named.as_ref(), checkpoint_id.as_str())
        {
            // Another project's: the same answer as one that is not there.
            if !entry.answers_to(&principal.key) {
                return Err(Box::new(checkpoint_not_found()));
            }
            if let Some(expected_sandbox) = raw_sandbox_id
                && entry.sandbox_id.as_str() != expected_sandbox
            {
                return Err(Box::new(checkpoint_not_found()));
            }
            return Ok((entry.instance_id, entry.state_digest));
        }
        if body.iter().all(u8::is_ascii_whitespace) {
            return Err(Box::new(checkpoint_not_found()));
        }
        let Ok(parsed) = serde_json::from_slice::<DeleteCheckpointBody>(body) else {
            return Err(Box::new(RunnerResponse::platform(
                &PlatformError::invalid_param("body", "expected sandbox_id and state_digest"),
            )));
        };
        let Some(raw_sandbox) = raw_sandbox_id.or(parsed.sandbox_id.as_deref()) else {
            return Err(Box::new(checkpoint_not_found()));
        };
        let Some(state_digest) = parsed.state_digest else {
            return Err(Box::new(RunnerResponse::platform(
                &PlatformError::invalid_param("state_digest", "expected state_digest"),
            )));
        };
        let id = self.addressed(raw_sandbox)?;
        let Some(instance_id) = id.instance_id() else {
            return Err(Box::new(checkpoint_not_found()));
        };
        // The tenant label below knows nothing of projects, so the registry is asked first: a
        // sandbox it records outside this key's scope is not there for this key.
        // One it holds no record of has no known project, so only an unscoped key reaches it.
        match self.sandboxes.reach(&id, principal) {
            Reach::Outside => return Err(Box::new(checkpoint_not_found())),
            Reach::Unrecorded if !principal.key.projects.reaches(None) => {
                return Err(Box::new(checkpoint_not_found()));
            }
            Reach::Unrecorded | Reach::Within(_) => {}
        }
        let Ok(owner) =
            MachineName::parse(format!("{TENANT_LABEL_PREFIX}{}", principal.key.tenant_id))
        else {
            return Err(Box::new(checkpoint_not_found()));
        };
        let probe = instance_id.clone();
        match self
            .backend
            .call(move |facade| facade.restore_owner(&probe))
            .await
        {
            Ok((Ok(Some(label)), _)) if label == owner => Ok((instance_id, state_digest)),
            Ok((Ok(_), _)) => Err(Box::new(checkpoint_not_found())),
            Ok((Err(_), _)) | Err(_) => Err(Box::new(RunnerResponse::runtime_busy())),
        }
    }
}
