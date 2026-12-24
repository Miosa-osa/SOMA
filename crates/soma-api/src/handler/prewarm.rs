//! The prewarm routes: what is prepared on this host, read and changed (ADR 0052).
//!
//! Served by the connection before a sandbox facade is opened, so a burst that holds every facade
//! cannot also block a change to what is prepared.

use serde::Serialize;

use super::{
    ApiError, Request, Response, Route, TENANT_HEADER, failure_body_with_result, identify, parse,
    refuse, resolve, success, support::platform_only,
};

/// Serves a prewarm request without a sandbox facade.
///
/// Identity is established first, as in [`crate::handler::handle`]. The connection calls this before it opens a
/// facade, so a burst that holds every facade cannot also block a change to what is prepared.
/// Any identified caller reads the set; only the platform replaces it, because it is every
/// tenant's warm pool.
#[must_use]
pub fn handle_prewarm(request: &Request) -> Response {
    let tenant = match identify(request.header(TENANT_HEADER)) {
        Ok(tenant) => tenant,
        Err(error) => return refuse("request", error),
    };
    match resolve(request) {
        Ok(Route::Prewarm(write)) => {
            let operation = Route::Prewarm(write).operation();
            if write
                && let Err(error) =
                    platform_only(&tenant, "only the platform changes what this host prewarms")
            {
                return refuse(operation, error);
            }
            prewarm_response(operation, write, &request.body)
        }
        Ok(_) => refuse("request", ApiError::not_found()),
        Err(error) => refuse("request", error),
    }
}

/// The body of `PUT /v1/prewarm`: the whole desired set.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PrewarmSetBody {
    targets: Vec<soma_local::PrewarmTarget>,
    /// The `revision` the caller read; the set is replaced only while it is still that one.
    #[serde(default)]
    if_revision: Option<String>,
}

#[derive(Serialize)]
struct PrewarmRefusal {
    #[serde(skip_serializing_if = "Option::is_none")]
    reference: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    budget_mib: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    requested_mib: Option<u64>,
    /// The revision the set has now, for a writer whose precondition no longer holds.
    #[serde(skip_serializing_if = "Option::is_none")]
    revision: Option<String>,
}

fn prewarm_response(operation: &'static str, write: bool, body: &[u8]) -> Response {
    if !write {
        return success(200, operation, &soma_local::prewarm_status(), None);
    }
    let set = match parse::<PrewarmSetBody>(body) {
        Ok(set) => set,
        Err(error) => return refuse(operation, error),
    };
    match soma_local::set_prewarm_targets_if(&set.targets, set.if_revision.as_deref()) {
        Ok(status) => success(200, operation, &status, None),
        Err(error) => prewarm_refusal(operation, error),
    }
}

/// Names a refused set, with the facts the caller needs to correct it.
fn prewarm_refusal(operation: &'static str, error: soma_local::PrewarmError) -> Response {
    use soma_local::PrewarmError as E;
    let nothing = PrewarmRefusal {
        reference: None,
        reason: None,
        budget_mib: None,
        requested_mib: None,
        revision: None,
    };
    let (api, detail) = match error {
        E::UnknownReference(reference) => (
            ApiError::new(
                422,
                "unknown_reference",
                "no Generation is prepared for this reference on this host",
                false,
            ),
            PrewarmRefusal {
                reference: Some(reference),
                ..nothing
            },
        ),
        E::InvalidTarget(reason) => (
            ApiError::new(422, "invalid_target", "the prewarm set is not valid", false),
            PrewarmRefusal {
                reason: Some(reason),
                ..nothing
            },
        ),
        E::BudgetExceeded {
            budget_mib,
            requested_mib,
        } => (
            ApiError::new(
                422,
                "prewarm_budget_exceeded",
                "the prewarm set asks for more memory than this host's budget",
                false,
            ),
            PrewarmRefusal {
                budget_mib: Some(budget_mib),
                requested_mib: Some(requested_mib),
                ..nothing
            },
        ),
        // Not retryable as sent: the caller reads the set again and decides what to write.
        E::RevisionMismatch { current } => (
            ApiError::new(
                409,
                "revision_mismatch",
                "the prewarm set changed since the revision this request names",
                false,
            ),
            PrewarmRefusal {
                revision: Some(current),
                ..nothing
            },
        ),
        E::Unsupported => (
            ApiError::new(
                501,
                "prewarm_unsupported",
                "this host does not prepare machines",
                false,
            ),
            nothing,
        ),
        E::StoreUnavailable(reason) => (
            ApiError::new(
                503,
                "prewarm_store_unavailable",
                "the prepared store on this host cannot be used",
                false,
            ),
            PrewarmRefusal {
                reason: Some(reason),
                ..nothing
            },
        ),
        E::Unpersisted(reason) => (
            ApiError::new(
                500,
                "prewarm_not_persisted",
                "the prewarm set was valid but could not be saved, so nothing changed",
                false,
            ),
            PrewarmRefusal {
                reason: Some(reason),
                ..nothing
            },
        ),
    };
    Response::new(
        api.status(),
        failure_body_with_result(operation, api, &detail),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A writer whose precondition failed is told the revision to read from, as a conflict.
    #[test]
    fn a_stale_revision_is_a_conflict_that_names_the_current_one() {
        let response = prewarm_refusal(
            "prewarm.set",
            soma_local::PrewarmError::RevisionMismatch {
                current: "abc".to_owned(),
            },
        );
        let body: serde_json::Value = serde_json::from_slice(&response.body).expect("an envelope");
        assert_eq!(response.status, 409);
        assert_eq!(body["error"]["code"], "revision_mismatch");
        assert_eq!(body["error"]["retryable"], false);
        assert_eq!(body["result"]["revision"], "abc");
    }

    /// A create that required a prepared machine and found none is a retryable conflict.
    #[test]
    fn a_short_prepared_pool_has_its_own_retryable_conflict() {
        let short = crate::failure::managed_error(&soma::ManagedFailure::Backend(
            soma::BackendFailureKind::PreparedPoolShort,
        ));
        assert_eq!(
            (short.status(), short.body().code, short.body().retryable),
            (409, "prepared_pool_short", true)
        );
        // A host that never serves the request from a pool says so, and is not asked again.
        let never = crate::failure::managed_error(&soma::ManagedFailure::Backend(
            soma::BackendFailureKind::PreparedNotOffered,
        ));
        assert_eq!(
            (never.status(), never.body().code, never.body().retryable),
            (422, "prepared_not_offered", false)
        );
    }
}
