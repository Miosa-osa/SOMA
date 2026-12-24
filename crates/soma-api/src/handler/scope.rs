//! Answers a request only for the tenant that owns the sandbox or volume it names (SOMA#222).
//!
//! Another tenant's sandbox answers exactly as one that does not exist, and a listing names only
//! the caller's own. An identity with no recorded owner is answered only to the platform
//! ([`crate::tenant::PLATFORM_TENANT`]), which also answers for every tenant's; see
//! [`crate::owners`].

use soma::{InstanceId, ManagedFailure, ManagedStateError, SandboxPhase};
use soma_hostd::FailureCode;

use crate::{
    envelope::ApiError,
    facade::SandboxFacade,
    failure::managed_error,
    http::response::Response,
    owners::{Access, Claim, Resource},
    report::SandboxListReport,
    route::Route,
    tenant::TenantId,
    volumes::VolumeFailure,
};

/// Refuses a route on a sandbox another tenant owns, as if that sandbox did not exist.
///
/// # Errors
///
/// Returns the absent sandbox's refusal, or a refusal when ownership cannot be read.
pub(crate) fn admit<F: SandboxFacade + ?Sized>(
    facade: &F,
    route: &Route,
    tenant: &TenantId,
) -> Result<(), ApiError> {
    route.addressed().map_or(Ok(()), |id| {
        require(facade, Resource::Sandbox, id.as_str(), tenant)
    })
}

/// Refuses the sandbox a volume request names when another tenant owns it.
///
/// The volume's own owner is what authorizes the request, so a sandbox whose record was released
/// after it ended, and that no tenant owns any more, does not strand the volume it left.
pub(super) fn not_anothers<F: SandboxFacade + ?Sized>(
    facade: &F,
    sandbox: &str,
    tenant: &TenantId,
) -> Result<(), ApiError> {
    let Some(owners) = facade.owners() else {
        return Ok(());
    };
    match owners
        .access(Resource::Sandbox, sandbox, tenant.as_str())
        .map_err(|_| unavailable())?
    {
        Access::Other if !tenant.is_platform() => Err(absent(Resource::Sandbox)),
        Access::Owner | Access::Other | Access::Unclaimed => Ok(()),
    }
}

/// Refuses an identity another tenant owns, as if it did not exist.
pub(super) fn require<F: SandboxFacade + ?Sized>(
    facade: &F,
    resource: Resource,
    identity: &str,
    tenant: &TenantId,
) -> Result<(), ApiError> {
    owns(facade, resource, identity, tenant)?
        .then_some(())
        .ok_or_else(|| absent(resource))
}

/// Whether `tenant` is the recorded owner of an identity, or the platform.
pub(super) fn owns<F: SandboxFacade + ?Sized>(
    facade: &F,
    resource: Resource,
    identity: &str,
    tenant: &TenantId,
) -> Result<bool, ApiError> {
    let Some(owners) = facade.owners() else {
        return Ok(true);
    };
    let access = owners
        .access(resource, identity, tenant.as_str())
        .map_err(|_| unavailable())?;
    Ok(match access {
        Access::Owner => true,
        Access::Other | Access::Unclaimed => tenant.is_platform(),
    })
}

/// Takes a sandbox identity for `tenant` ahead of the create that names it, as the attach of its
/// volume does.
///
/// An identity no tenant owns whose sandbox is already on this host was written before owners
/// were recorded, so it is not handed to the first tenant that names it.
pub(super) fn reserve<F: SandboxFacade + ?Sized>(
    facade: &mut F,
    identity: &InstanceId,
    tenant: &TenantId,
) -> Result<bool, ApiError> {
    let Some(owners) = facade.owners() else {
        return Ok(false);
    };
    let access = owners
        .access(Resource::Sandbox, identity.as_str(), tenant.as_str())
        .map_err(|_| unavailable())?;
    match access {
        Access::Owner => Ok(false),
        Access::Other | Access::Unclaimed if tenant.is_platform() => Ok(false),
        Access::Other => Err(absent(Resource::Sandbox)),
        Access::Unclaimed if unowned_here(facade, identity, tenant)? => {
            Err(absent(Resource::Sandbox))
        }
        Access::Unclaimed => claim(facade, Resource::Sandbox, identity.as_str(), tenant),
    }
}

/// Takes the identity a launch is about to use for `tenant`, as [`claim`] does.
///
/// An identity no tenant owns whose sandbox is already here is refused as one in use before any
/// owner is written, so naming a runner's sandbox never makes the caller its owner, not even for
/// as long as the launch takes to be refused.
pub(super) fn claim_launch<F: SandboxFacade + ?Sized>(
    facade: &mut F,
    identity: &InstanceId,
    tenant: &TenantId,
) -> Result<bool, ApiError> {
    if unowned_here(facade, identity, tenant)? {
        return Err(taken());
    }
    claim(facade, Resource::Sandbox, identity.as_str(), tenant)
}

/// Whether the sandbox `tenant` names is already on this host with no owner recorded.
pub(super) fn unowned_here<F: SandboxFacade + ?Sized>(
    facade: &mut F,
    identity: &InstanceId,
    tenant: &TenantId,
) -> Result<bool, ApiError> {
    let Some(owners) = facade.owners() else {
        return Ok(false);
    };
    let access = owners
        .access(Resource::Sandbox, identity.as_str(), tenant.as_str())
        .map_err(|_| unavailable())?;
    Ok(!tenant.is_platform()
        && access == Access::Unclaimed
        && facade
            .holds(identity)
            .map_err(|failure| managed_error(&failure))?)
}

/// Gives back the identity a failed launch, attach or import took, unless a sandbox or a volume of
/// the tenant is there, or other work on the same identity relies on the owner recorded here.
///
/// The caller lets go of its own hold on the identity ([`crate::owners::launching`]) first.
/// What a launch that could not finish its cleanup left is still the tenant's to destroy or retry;
/// without an owner only the platform could reach it.
pub(super) fn release_launch<F: SandboxFacade + ?Sized>(
    facade: &mut F,
    identity: &InstanceId,
    tenant: &TenantId,
) {
    let Some(_alone) = crate::owners::releasing(identity) else {
        return;
    };
    if tenant.is_platform()
        || matches!(facade.holds(identity), Ok(false))
            && !super::volume::may_have_one(facade, identity, tenant)
    {
        release(facade, Resource::Sandbox, identity.as_str());
    }
}

/// The sandboxes on this host that are not ending and that no owner record names.
///
/// Every tenant reads such a sandbox as absent, so each is named on the service's log when it
/// starts and in `GET /v1/capacity`, until the platform records its owner, rather than going
/// quiet as a 404 to the customer it belongs to.
///
/// # Errors
///
/// Returns the listing's refusal, or a refusal when an owner record cannot be read.
pub fn ownerless<F: SandboxFacade + ?Sized>(facade: &mut F) -> Result<Vec<InstanceId>, ApiError> {
    let listing = facade.list().map_err(|failure| managed_error(&failure))?;
    let Some(owners) = facade.owners() else {
        return Ok(Vec::new());
    };
    let mut ownerless = Vec::new();
    for entry in listing.entries() {
        if entry.phase() == SandboxPhase::Terminating {
            continue;
        }
        let id = entry.instance_id();
        if owners
            .owner(Resource::Sandbox, id.as_str())
            .map_err(|_| unavailable())?
            .is_none()
        {
            ownerless.push(id.clone());
        }
    }
    Ok(ownerless)
}

/// Takes an identity for `tenant`: a sandbox's before the launch that creates it runs, a volume's
/// once the host accepted its attach.
///
/// Answers whether this request took it first, so the caller gives it back if the operation then
/// fails. An identity another tenant holds is refused as one already in use.
pub(super) fn claim<F: SandboxFacade + ?Sized>(
    facade: &F,
    resource: Resource,
    identity: &str,
    tenant: &TenantId,
) -> Result<bool, ApiError> {
    let Some(owners) = facade.owners() else {
        return Ok(false);
    };
    match owners
        .claim(resource, identity, tenant.as_str())
        .map_err(|_| unavailable())?
    {
        Claim::New => Ok(true),
        Claim::Kept => Ok(false),
        Claim::Refused => Err(held(resource)),
    }
}

/// The refusal of an identity another tenant holds, as one already in use.
pub(super) fn held(resource: Resource) -> ApiError {
    match resource {
        Resource::Sandbox => taken(),
        Resource::Volume => VolumeFailure::Refused(FailureCode::VolumeBusy as u16).refusal(),
    }
}

/// Gives back an identity a failed create took, so the identity is free again.
pub(super) fn release<F: SandboxFacade + ?Sized>(facade: &F, resource: Resource, identity: &str) {
    if let Some(owners) = facade.owners() {
        let _ignored = owners.forget(resource, identity);
    }
}

/// Lists the sandboxes on this host that `tenant` may see.
pub(super) fn list<F: SandboxFacade + ?Sized>(
    facade: &mut F,
    operation: &'static str,
    tenant: &TenantId,
) -> Result<Response, ApiError> {
    let listing = facade.list().map_err(|failure| managed_error(&failure))?;
    let mut report = SandboxListReport::from_listing(&listing);
    if let Some(owners) = facade.owners() {
        let visible = |id: &InstanceId| {
            owners
                .access(Resource::Sandbox, id.as_str(), tenant.as_str())
                .map(|access| access == Access::Owner || tenant.is_platform())
                .map_err(|_| unavailable())
        };
        let mut kept = Vec::with_capacity(report.sandboxes.len());
        for entry in report.sandboxes {
            if visible(&entry.instance_id)? {
                kept.push(entry);
            }
        }
        report.sandboxes = kept;
        report.count = report.sandboxes.len();
        let mut unreadable = Vec::with_capacity(report.unreadable.len());
        for entry in report.unreadable {
            if visible(&entry.instance_id)? {
                unreadable.push(entry);
            }
        }
        report.unreadable = unreadable;
    }
    Ok(super::success(200, operation, &report, None))
}

fn taken() -> ApiError {
    managed_error(&ManagedFailure::State(
        ManagedStateError::MachineAlreadyExists,
    ))
}

fn absent(resource: Resource) -> ApiError {
    match resource {
        Resource::Sandbox => {
            managed_error(&ManagedFailure::State(ManagedStateError::MachineNotFound))
        }
        Resource::Volume => VolumeFailure::Refused(FailureCode::VolumeMissing as u16).refusal(),
    }
}

pub(super) fn unavailable() -> ApiError {
    ApiError::new(
        503,
        "ownership_unavailable",
        "the owner of the named resource could not be read",
        true,
    )
}
