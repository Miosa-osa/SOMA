//! Commit and abort of a checkpoint received from off-host storage (ADR 0077).
//!
//! The raw export and receive routes are served by the connection (`crate::transfer`); these two
//! carry small JSON bodies and run like any other handler, platform tenant only.

use super::{ApiError, Response, SandboxFacade, parse};
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
use super::{scope, success};
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
use crate::{owners::Resource, transfer::import_refusal};
use crate::{route::TransferRoute, tenant::TenantId, transfer::refusal};

/// What a commit publishes: the capture's owner and full receipt, and whether it reserves an
/// Instance this host does not hold (ADR 0066) rather than serving the one it does.
// Off Linux the body is only parsed, so a malformed commit is still refused as malformed.
#[cfg_attr(
    not(all(target_os = "linux", target_arch = "x86_64")),
    allow(dead_code)
)]
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CommitBody {
    owner: soma::MachineName,
    #[serde(deserialize_with = "crate::handler::checkpoint::guest::echoed")]
    receipt: soma_local::CheckpointReceipt,
    #[serde(default)]
    absent: bool,
    /// For an absent Instance, the tenant that owns it, recorded before the import so the
    /// recovered sandbox answers its owner and not only the platform.
    #[serde(default)]
    tenant: Option<String>,
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[derive(serde::Serialize)]
struct Published<'a> {
    import_id: &'a str,
    instance_id: &'a str,
    checkpoint_id: &'a str,
    state: &'static str,
}

pub(super) fn serve<F: SandboxFacade + ?Sized>(
    facade: &mut F,
    route: &TransferRoute,
    body: &[u8],
    tenant: &TenantId,
) -> Result<Response, ApiError> {
    if !tenant.is_platform() {
        return Err(ApiError::not_found());
    }
    match route {
        TransferRoute::Commit(import) => commit(facade, import, body, route.operation()),
        TransferRoute::Abort(import) => abort(import, route.operation()),
        // Both stream their bodies and are answered by the connection before any handler runs.
        TransferRoute::Export | TransferRoute::Receive(..) => Err(ApiError::not_found()),
    }
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn commit<F: SandboxFacade + ?Sized>(
    facade: &mut F,
    import: &soma::OperationId,
    body: &[u8],
    operation: &'static str,
) -> Result<Response, ApiError> {
    let body: CommitBody = parse(body)?;
    let stage = soma_local::ImportStage::existing(import).map_err(import_refusal)?;
    let instance = &body.receipt.instance_id;
    let tenant = match body.tenant.as_deref().filter(|_| body.absent) {
        Some(tenant) => Some(crate::tenant::identify(Some(tenant))?),
        None => None,
    };
    owned_by(facade, instance, tenant.as_ref(), |facade| {
        facade.commit_checkpoint_import(&body.owner, &body.receipt, &stage, body.absent)
    })?;
    super::checkpoint::keep_owners(facade);
    Ok(success(
        200,
        operation,
        &Published {
            import_id: import.as_str(),
            instance_id: body.receipt.instance_id.as_str(),
            checkpoint_id: body.receipt.checkpoint_id.as_str(),
            state: "published",
        },
        None,
    ))
}

/// Runs `import` with `tenant`, when there is one, recorded as the owner of `instance`.
///
/// A sandbox already here that nobody owns gets its owner only once the import is accepted, which
/// is a repeat of the import that brought it. A refused import never makes anybody its owner.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn owned_by<F: SandboxFacade + ?Sized>(
    facade: &mut F,
    instance: &soma::InstanceId,
    tenant: Option<&TenantId>,
    import: impl FnOnce(&mut F) -> Result<(), soma_local::CheckpointFailure>,
) -> Result<(), ApiError> {
    let Some(tenant) = tenant else {
        return import(facade).map_err(refusal);
    };
    let held = scope::launching(facade, instance)?;
    let unowned = scope::unowned_here(facade, instance, tenant)?;
    let claim = |facade: &F| scope::claim(facade, Resource::Sandbox, instance.as_str(), tenant);
    let claimed = !unowned && claim(facade)?;
    if let Err(failure) = import(facade) {
        drop(held);
        if claimed {
            super::ended::give_back(facade, instance);
        }
        return Err(refusal(failure));
    }
    if unowned {
        claim(facade)?;
    }
    Ok(())
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn abort(import: &soma::OperationId, operation: &'static str) -> Result<Response, ApiError> {
    match soma_local::ImportStage::existing(import) {
        Ok(stage) => stage.abort().map_err(refusal)?,
        // An abort of a stage that is already gone has nothing left to do.
        Err(soma_local::ImportRefusal::Unknown) => {}
        Err(refused) => return Err(import_refusal(refused)),
    }
    Ok(success(
        200,
        operation,
        &serde_json::json!({"import_id": import.as_str(), "state": "absent"}),
        None,
    ))
}

#[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
fn commit<F: SandboxFacade + ?Sized>(
    _facade: &mut F,
    _import: &soma::OperationId,
    body: &[u8],
    _operation: &'static str,
) -> Result<Response, ApiError> {
    let _body: CommitBody = parse(body)?;
    Err(refusal(soma_local::CheckpointFailure::Unsupported))
}

#[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
fn abort(_import: &soma::OperationId, _operation: &'static str) -> Result<Response, ApiError> {
    Err(refusal(soma_local::CheckpointFailure::Unsupported))
}

#[cfg(all(test, target_os = "linux", target_arch = "x86_64"))]
mod tests;
