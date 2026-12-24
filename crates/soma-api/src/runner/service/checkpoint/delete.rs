//! Which checkpoint a delete names: the runner's own record of it, or the caller's body.

use soma::{GenerationId, InstanceId, MachineName, OperationId};

use crate::runner::{
    ids::SandboxId, keys::Principal, public_wire::PlatformError, sandboxes::Reach,
};

use super::{
    super::{Runner, RunnerResponse, TENANT_LABEL_PREFIX},
    refusal::checkpoint_not_found,
};

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct DeleteCheckpointBody {
    sandbox_id: Option<String>,
    state_digest: Option<GenerationId>,
}

impl Runner {
    /// The Instance and state digest of the checkpoint a delete names.
    ///
    /// `named` is the sandbox of a route that names one, which the caller has already checked
    /// is this runner's. A sandbox named only in the body is checked here, before the host is
    /// asked anything about it.
    pub(super) async fn resolve_checkpoint_for_delete(
        &self,
        principal: &Principal,
        checkpoint_id: &OperationId,
        named: Option<&SandboxId>,
        body: &[u8],
    ) -> Result<(InstanceId, GenerationId), Box<RunnerResponse>> {
        // Only this tenant's own entries are looked at. Another tenant that gave a checkpoint
        // the same id leaves this lookup as it would be without it, and so falls through to
        // the body below instead of answering for a checkpoint that is not its own.
        let instance = named.and_then(SandboxId::instance_id);
        let tenant = &principal.key.tenant_id;
        if let Some(entry) = self
            .checkpoints
            .get(tenant, instance.as_ref(), checkpoint_id.as_str())
        {
            // Another project's: the same answer as one that is not there.
            if !entry.answers_to(&principal.key) {
                return Err(Box::new(checkpoint_not_found()));
            }
            if named.is_some_and(|expected| entry.sandbox_id != *expected) {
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
        if named.is_none() && parsed.sandbox_id.is_none() {
            return Err(Box::new(checkpoint_not_found()));
        }
        let Some(state_digest) = parsed.state_digest else {
            return Err(Box::new(RunnerResponse::platform(
                &PlatformError::invalid_param("state_digest", "expected state_digest"),
            )));
        };
        let id = match (named, parsed.sandbox_id.as_deref()) {
            (Some(named), _) => named.clone(),
            (None, Some(raw)) => self.addressed(raw)?,
            (None, None) => return Err(Box::new(checkpoint_not_found())),
        };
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
