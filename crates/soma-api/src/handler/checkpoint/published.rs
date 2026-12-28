//! Lists what a sandbox has published, so a caller can reconcile its own records (ADR 0093).

use serde::Serialize;
use soma::InstanceId;
use soma_local::CheckpointReceipt;

use crate::{
    envelope::ApiError,
    facade::SandboxFacade,
    http::response::Response,
    owners::{Access, Resource},
    route::Route,
    tenant::TenantId,
};

/// Keeps the recorded owner of each sandbox beside its checkpoints, which outlive the record.
pub(in crate::handler) fn keep_owners<F: SandboxFacade + ?Sized>(facade: &F) {
    if let Some(owners) = facade.owners() {
        facade.record_checkpoint_tenants(&|sandbox| {
            let owner = owners.owner(Resource::Sandbox, sandbox.as_str());
            owner.ok().flatten()
        });
    }
}

/// Whether the route lists or discards checkpoints `tenant` captured of a sandbox that has no
/// owner record any more, as after a reboot of the host.
///
/// # Errors
///
/// Returns a refusal when that cannot be read: answered as absent, a caller would forget a
/// checkpoint whose files are still on the host.
pub(in crate::handler) fn kept_for<F: SandboxFacade + ?Sized>(
    facade: &F,
    route: &Route,
    tenant: &TenantId,
) -> Result<bool, ApiError> {
    let (Route::ListCheckpoints(sandbox) | Route::DiscardCheckpoint(sandbox)) = route else {
        return Ok(false);
    };
    let Some(owners) = facade.owners() else {
        return Ok(false);
    };
    let access = owners
        .access(Resource::Sandbox, sandbox.as_str(), tenant.as_str())
        .map_err(|_| crate::handler::scope::unavailable())?;
    if access != Access::Unclaimed || tenant.is_platform() {
        return Ok(false);
    }
    let kept = facade
        .checkpoint_tenant(sandbox)
        .map_err(super::refusal::listing)?;
    Ok(kept.as_deref() == Some(tenant.as_str()))
}

#[derive(Serialize)]
struct Published<'a> {
    instance_id: &'a InstanceId,
    checkpoints: Vec<CheckpointReceipt>,
}

/// Answers the receipt of every checkpoint the sandbox has published on this host.
///
/// Each entry is the receipt its capture answered, so a caller whose capture timed out can
/// record or discard what the host published without it. A sandbox with none answers an empty
/// list, and so does a host with no checkpoint store. A facade that cannot list checkpoints
/// refuses, because it cannot say there are none.
pub(in crate::handler) fn list<F: SandboxFacade + ?Sized>(
    facade: &mut F,
    instance: &InstanceId,
) -> Result<Response, ApiError> {
    let checkpoints = facade
        .checkpoints(instance)
        .map_err(super::refusal::listing)?;
    Ok(super::super::success(
        200,
        "sandbox.checkpoint.list",
        &Published {
            instance_id: instance,
            checkpoints,
        },
        None,
    ))
}
