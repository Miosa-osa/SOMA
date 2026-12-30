//! Lists what a sandbox has published, so a caller can reconcile its own records (ADR 0093).

use serde::Serialize;
use soma::InstanceId;

use crate::{
    envelope::ApiError,
    facade::SandboxFacade,
    handler::scope,
    http::response::Response,
    owners::{Access, Resource},
    route::Route,
    tenant::TenantId,
};

use super::guest::Taken;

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
        .map_err(|_| scope::unavailable())?;
    if access != Access::Unclaimed || tenant.is_platform() {
        return Ok(false);
    }
    let kept = facade
        .checkpoint_tenant(sandbox)
        .map_err(super::refusal::listing)?;
    Ok(kept.as_deref() == Some(tenant.as_str()))
}

/// Records `tenant` as the owner of a sandbox on this host that has none, when the tenant kept
/// beside all of its checkpoints is that one.
///
/// A reboot can clear the owner while the record of a paused sandbox is taken back, and its
/// tenant could otherwise neither resume it nor attach its volume (ADR 0120).
///
/// # Errors
///
/// Returns a refusal when that cannot be read: answered as absent, a caller would give up a
/// sandbox that is still there.
pub(in crate::handler) fn own_again<F: SandboxFacade + ?Sized>(
    facade: &mut F,
    sandbox: &InstanceId,
    tenant: &TenantId,
) -> Result<(), ApiError> {
    if !scope::unowned_here(facade, sandbox, tenant)? {
        return Ok(());
    }
    let kept = facade
        .checkpoint_tenant(sandbox)
        .map_err(super::refusal::listing)?;
    if kept.as_deref() == Some(tenant.as_str()) {
        scope::claim(facade, Resource::Sandbox, sandbox.as_str(), tenant)?;
    }
    Ok(())
}

#[derive(Serialize)]
struct Published<'a> {
    instance_id: &'a InstanceId,
    checkpoints: Vec<Taken>,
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
        .map_err(super::refusal::listing)?
        .into_iter()
        .map(|receipt| Taken::of(facade, receipt, false))
        .collect();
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
