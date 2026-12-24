//! The prepared-store route: plan, and when asked apply, a prune (ADR 0054).
//!
//! Served with a facade, because what still uses a Generation is what the durable store's records
//! say, and the facade is what reads them. The facade is asked twice on an applied prune: once to
//! plan and once after the entries are out of the root, so a launch that recorded itself in
//! between keeps its entry.

mod publish;

use serde::Serialize;
use soma_local::{CatalogError, InstanceHolds, PreparedSummary, PruneError, PruneRequest};

pub(super) use publish::publish;

use super::{
    ApiError, Response, failure_body_with_result, optional_body, success, support::platform_only,
};
use crate::{facade::SandboxFacade, failure::managed_error, tenant::TenantId};

#[derive(Serialize)]
struct PreparedList {
    entries: Vec<PreparedSummary>,
    count: usize,
}

/// Lists what the prepared store can launch, as a launch would resolve each entry.
///
/// Only the platform places work by it, so no tenant reads which Generations a host holds.
pub(super) fn catalog(operation: &'static str, tenant: &TenantId) -> Result<Response, ApiError> {
    platform_only(tenant, "only the platform reads the prepared store")?;
    match soma_local::prepared_catalog() {
        Ok(entries) => Ok(success(
            200,
            operation,
            &PreparedList {
                count: entries.len(),
                entries,
            },
            None,
        )),
        Err(CatalogError::Unsupported) => Err(ApiError::new(
            501,
            "prepared_store_unavailable",
            "this host has no prepared store",
            false,
        )),
        Err(CatalogError::StoreUnavailable) => Err(ApiError::new(
            503,
            "prepared_store_unreadable",
            "the prepared store on this host cannot be read",
            true,
        )),
    }
}

/// Plans a prune and, when the body says `apply`, performs it.
///
/// An absent body is a dry run with nothing kept beyond what this host pins itself. What a prune
/// releases is every tenant's, so only the platform may ask.
pub(super) fn prune<F: SandboxFacade + ?Sized>(
    facade: &mut F,
    operation: &'static str,
    body: &[u8],
    tenant: &TenantId,
) -> Result<Response, ApiError> {
    platform_only(tenant, "only the platform prunes the prepared store")?;
    let request = optional_body::<PruneRequest>(body)?;
    let mut instances = || holds(facade);
    Ok(match soma_local::prune_prepared(&request, &mut instances) {
        Ok(plan) => success(200, operation, &plan, None),
        Err(error) => refusal(operation, error),
    })
}

/// What the sandboxes and the Suspensions of this service still need of the prepared store, in the
/// order that misses no sandbox suspended in between.
fn holds<F: SandboxFacade + ?Sized>(facade: &mut F) -> Result<InstanceHolds, String> {
    let listing = facade
        .list()
        .map_err(|failure| managed_error(&failure).body().code.to_owned())?;
    let mut holds = InstanceHolds::from_listing(&listing);
    let suspended = facade.suspension_holds().map_err(|failure| {
        eprintln!("soma-api: a prune could not read the suspensions: {failure:?}");
        "the suspension store could not be read".to_owned()
    })?;
    holds.extend(suspended);
    Ok(holds)
}

#[derive(Serialize)]
struct PruneRefusal {
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
}

/// Names a refused prune, with the reason the caller needs to correct it.
fn refusal(operation: &'static str, error: PruneError) -> Response {
    let code = error.code();
    let (api, reason) = match error {
        PruneError::Unsupported => (
            ApiError::new(501, code, "this host has no prepared store", false),
            None,
        ),
        PruneError::StoreUnavailable(reason) => (
            ApiError::new(
                503,
                code,
                "the prepared store on this host cannot be read",
                false,
            ),
            Some(reason),
        ),
        PruneError::KeepRequired => (
            ApiError::new(
                422,
                code,
                "an applied prune must name every reference the caller still needs in keep",
                false,
            ),
            None,
        ),
        PruneError::InvalidKeep(reason) => (
            ApiError::new(422, code, "the keep list is not valid", false),
            Some(reason),
        ),
        PruneError::InstancesUnavailable(reason) => (
            ApiError::new(
                503,
                code,
                "what holds each Generation could not be read, so nothing can be shown unused",
                true,
            ),
            Some(reason),
        ),
        PruneError::Busy => (
            ApiError::new(409, code, "another prune is running on this host", true),
            None,
        ),
    };
    Response::new(
        api.status(),
        failure_body_with_result(operation, api, &PruneRefusal { reason }),
    )
}
