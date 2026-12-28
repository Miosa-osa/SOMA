//! Which checkpoint a delete names: the runner's own record of it, or the caller's body.

use std::sync::atomic::Ordering;

use soma::{GenerationId, InstanceId, MachineName, OperationId};

use crate::runner::{
    ids::SandboxId, keys::Principal, public_wire::PlatformError, sandboxes::Reach,
};

use super::{
    super::{Runner, RunnerResponse, TENANT_LABEL_PREFIX},
    refusal::checkpoint_not_found,
};

#[derive(Default, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct DeleteCheckpointBody {
    sandbox_id: Option<String>,
    state_digest: Option<GenerationId>,
}

impl Runner {
    /// The Instance and state digest of the checkpoint a delete names.
    ///
    /// `named` is the sandbox of a route that names one, which the caller has already checked
    /// is this runner's. A sandbox named only in the body is checked here, before the index or
    /// the host is asked anything about it.
    ///
    /// Everything the caller stated is read first and binds the lookup: an id is the caller's
    /// own word, two of its sandboxes may each hold a checkpoint under it, and a delete that
    /// names one of them must never remove the other's.
    pub(super) async fn resolve_checkpoint_for_delete(
        &self,
        principal: &Principal,
        checkpoint_id: &OperationId,
        named: Option<&SandboxId>,
        body: &[u8],
    ) -> Result<(InstanceId, GenerationId), Box<RunnerResponse>> {
        let stated = !body.iter().all(u8::is_ascii_whitespace);
        let body = if stated {
            serde_json::from_slice::<DeleteCheckpointBody>(body)
                .map_err(|_| invalid("body", "expected sandbox_id and state_digest"))?
        } else {
            DeleteCheckpointBody::default()
        };
        let id = match (named, body.sandbox_id.as_deref()) {
            (Some(named), Some(raw)) if SandboxId::parse(raw).as_ref() != Some(named) => {
                return Err(invalid(
                    "sandbox_id",
                    "the body names another sandbox than the path",
                ));
            }
            (Some(named), _) => Some(named.clone()),
            (None, Some(raw)) => Some(self.addressed(raw)?),
            (None, None) => None,
        };
        let instance = match &id {
            None => None,
            Some(id) => Some(
                id.instance_id()
                    .ok_or_else(|| Box::new(checkpoint_not_found()))?,
            ),
        };
        // While a recovery is pending, the index and the projects of the previous run are still to
        // be read back, so what they do not know is not known to be gone. This is read before
        // they are: one that ends in between is then waited for, and not taken for a full index.
        let recovering = self.sandboxes.recovering.load(Ordering::Acquire);
        // Only this tenant's own entries are looked at. Another tenant that gave a checkpoint
        // the same id leaves this lookup as it would be without it, and so falls through to
        // the tenant label below instead of answering for a checkpoint that is not its own.
        let tenant = &principal.key.tenant_id;
        if let Some(entry) = self
            .checkpoints
            .get(tenant, instance.as_ref(), checkpoint_id.as_str())
        {
            // Another project's: the same answer as one that is not there.
            if !entry.answers_to(&principal.key) {
                return Err(Box::new(checkpoint_not_found()));
            }
            // A digest the caller stated is the one the host is asked to match, and the host
            // refuses a checkpoint that carries another.
            let state_digest = body.state_digest.unwrap_or(entry.state_digest);
            return Ok((entry.instance_id, state_digest));
        }
        let missing = || {
            Box::new(if recovering {
                RunnerResponse::runtime_busy()
            } else {
                checkpoint_not_found()
            })
        };
        let (Some(id), Some(instance_id), true) = (id, instance, stated) else {
            return Err(missing());
        };
        let Some(state_digest) = body.state_digest else {
            // The index supplies a digest the caller left out, once it is read back.
            if recovering {
                return Err(missing());
            }
            return Err(invalid("state_digest", "expected state_digest"));
        };
        // The tenant label below knows nothing of projects, so the registry is asked first: a
        // sandbox it records outside this key's scope is not there for this key.
        // One it holds no record of has no known project, so only an unscoped key reaches it.
        match self.sandboxes.reach(&id, principal) {
            Reach::Outside => return Err(Box::new(checkpoint_not_found())),
            Reach::Unrecorded if !principal.key.projects.reaches(None) => return Err(missing()),
            Reach::Unrecorded | Reach::Within(_) => {}
        }
        let Ok(owner) =
            MachineName::parse(format!("{TENANT_LABEL_PREFIX}{}", principal.key.tenant_id))
        else {
            return Err(Box::new(checkpoint_not_found()));
        };
        let (probe, tenant) = (instance_id.clone(), tenant.clone());
        match self
            .backend
            .call(move |facade| match facade.checkpoint_owner(&probe) {
                Ok(Some(label)) => Ok(label == owner),
                // A reboot of the host clears the sandbox's record and not its checkpoints.
                Ok(None) => facade
                    .checkpoint_tenant(&probe)
                    .map(|kept| kept.as_ref() == Some(&tenant))
                    .map_err(|_| ()),
                Err(_) => Err(()),
            })
            .await
        {
            Ok((Ok(true), _)) => Ok((instance_id, state_digest)),
            Ok((Ok(_), _)) => Err(Box::new(checkpoint_not_found())),
            Ok((Err(()), _)) | Err(_) => Err(Box::new(RunnerResponse::runtime_busy())),
        }
    }
}

fn invalid(field: &str, message: &str) -> Box<RunnerResponse> {
    Box::new(RunnerResponse::platform(&PlatformError::invalid_param(
        field, message,
    )))
}
