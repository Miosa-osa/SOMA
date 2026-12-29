//! A capture its tenant asked for, and what a tenant keeps on this host (ADR 0119).

use serde::Serialize;
use soma::{InstanceId, OperationId};
use soma_local::{
    CheckpointLimits, CheckpointReceipt, CheckpointsOf, KeptCheckpoint, TenantCheckpointFailure,
};

use crate::{
    envelope::ApiError, facade::SandboxFacade, http::response::Response, owners::Resource,
    tenant::TenantId, tenant_storage,
};

/// Says that a capture is one the tenant asked for, with the most its plan lets it keep on this
/// host. A capture without this is the platform's own work and counts against nothing.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TenantRequestBody {
    max_count: Option<u64>,
    max_bytes: Option<u64>,
}

pub(super) fn capture<F: SandboxFacade + ?Sized>(
    facade: &mut F,
    instance: &InstanceId,
    operation: &OperationId,
    request: &TenantRequestBody,
    caller: &TenantId,
    flush_millis: Option<u32>,
) -> Result<CheckpointReceipt, ApiError> {
    // The platform may ask for its tenant, and the checkpoint is then that tenant's.
    let owner = match facade.owners() {
        Some(owners) => owners
            .owner(Resource::Sandbox, instance.as_str())
            .map_err(|_| crate::handler::scope::unavailable())?,
        None => None,
    };
    let tenant = match owner.as_deref() {
        Some(owner) => owner,
        // Kept as the platform's, it would share its limit with every other tenant's.
        None if caller.is_platform() => return Err(tenant_unknown()),
        None => caller.as_str(),
    };
    let limits = CheckpointLimits {
        max_count: request.max_count,
        max_bytes: request.max_bytes,
    };
    tenant_storage::capture_for(facade, tenant, limits, instance, operation, flush_millis)
        .map_err(refusal)
}

fn tenant_unknown() -> ApiError {
    ApiError::new(
        409,
        "checkpoint_tenant_unknown",
        "this host has no record of the sandbox's tenant; leave out `tenant_request`",
        false,
    )
}

fn refusal(failure: TenantCheckpointFailure) -> ApiError {
    match failure {
        TenantCheckpointFailure::TooMany(_) => ApiError::new(
            403,
            "checkpoint_count_exceeded",
            "the tenant keeps as many checkpoints on this host as `max_count` allows; discard one",
            false,
        ),
        TenantCheckpointFailure::TooLarge(_) => ApiError::new(
            403,
            "checkpoint_bytes_exceeded",
            "the tenant's checkpoints on this host would take more than `max_bytes`; discard one",
            false,
        ),
        TenantCheckpointFailure::Capture(failure) => super::refusal::capture(failure),
    }
}

#[derive(Serialize)]
struct Kept {
    checkpoints: Vec<KeptEntry>,
    count: usize,
    disk_bytes: u64,
}

/// The receipt is a member of its own, so that a caller can send it back as it was captured.
#[derive(Serialize)]
struct KeptEntry {
    checkpoint: CheckpointReceipt,
    disk_bytes: u64,
    tenant: Option<String>,
    tenant_requested: bool,
}

/// Lists the checkpoints `caller` keeps on this host, or everyone's for the platform.
pub(in crate::handler) fn list<F: SandboxFacade + ?Sized>(
    facade: &F,
    operation: &'static str,
    caller: &TenantId,
) -> Result<Response, ApiError> {
    super::keep_owners(facade);
    let of = if caller.is_platform() {
        CheckpointsOf::Everyone
    } else {
        CheckpointsOf::Tenant(caller.as_str())
    };
    let kept = tenant_storage::kept(facade, of).map_err(super::refusal::listing)?;
    let report = Kept {
        count: kept.len(),
        disk_bytes: kept.iter().map(|kept| kept.disk_bytes).sum(),
        checkpoints: kept.into_iter().map(entry).collect(),
    };
    Ok(super::super::success(200, operation, &report, None))
}

fn entry(kept: KeptCheckpoint) -> KeptEntry {
    KeptEntry {
        checkpoint: kept.receipt,
        disk_bytes: kept.disk_bytes,
        tenant: kept.tenant,
        tenant_requested: kept.tenant_requested,
    }
}
