//! Platform-only prepared Generation publication route (`POST /v1/prepared/generations`).

#[cfg(test)]
mod tests;

use serde::Serialize;
use soma_local::{PublishPreparedError, PublishPreparedOutcome, PublishPreparedRequest};

use crate::{
    envelope::{ApiError, failure_body_with_result},
    handler::support::{parse, success},
    http::response::Response,
    tenant::TenantId,
};

/// Verifies and publishes (or locally compiles, certifies, and publishes) one prepared Generation
/// into the host's `SOMA_GENERATION_STORE`.
///
/// Only the platform tenant may publish Generations; every other caller receives `403`.
pub(in crate::handler) fn publish(
    operation: &'static str,
    body: &[u8],
    tenant: &TenantId,
) -> Result<Response, ApiError> {
    publish_with(
        operation,
        body,
        tenant,
        soma_local::publish_prepared_generation,
    )
}

/// Core publication handler parameterized by its backend publisher so surface and refusal mapping
/// can be verified independently of host store state.
pub(crate) fn publish_with<F>(
    operation: &'static str,
    body: &[u8],
    tenant: &TenantId,
    publisher: F,
) -> Result<Response, ApiError>
where
    F: FnOnce(&PublishPreparedRequest) -> Result<PublishPreparedOutcome, PublishPreparedError>,
{
    if !tenant.is_platform() {
        return Err(ApiError::new(
            403,
            "platform_only",
            "only the platform publishes prepared Generations",
            false,
        ));
    }
    let request = parse::<PublishPreparedRequest>(body)?;
    Ok(match publisher(&request) {
        Ok(outcome) => {
            let status = if outcome.created { 201 } else { 200 };
            success(status, operation, &outcome.summary, None)
        }
        Err(error) => refusal(operation, error),
    })
}

#[derive(Default, Serialize)]
struct PublishRefusal {
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reference: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    existing_generation_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    requested_generation_id: Option<String>,
}

impl PublishRefusal {
    fn reason(reason: String) -> Self {
        Self {
            reason: Some(reason),
            ..Self::default()
        }
    }
}

fn refusal(operation: &'static str, error: PublishPreparedError) -> Response {
    let code = error.code();
    let (api, detail) = match error {
        PublishPreparedError::Unsupported => (
            ApiError::new(501, code, "this host has no prepared store", false),
            PublishRefusal::default(),
        ),
        PublishPreparedError::StoreUnavailable(reason) => (
            ApiError::new(
                503,
                code,
                "the prepared store on this host cannot be used",
                true,
            ),
            PublishRefusal::reason(reason),
        ),
        PublishPreparedError::InvalidReference(reason) => (
            ApiError::new(422, code, "the image reference is not valid", false),
            PublishRefusal::reason(reason),
        ),
        PublishPreparedError::InvalidSource(reason) => (
            ApiError::new(422, code, "the Generation source is not valid", false),
            PublishRefusal::reason(reason),
        ),
        PublishPreparedError::VerificationFailed(reason) => (
            ApiError::new(
                422,
                code,
                "the staged Generation failed cryptographic verification",
                false,
            ),
            PublishRefusal::reason(reason),
        ),
        PublishPreparedError::ReferenceConflict {
            reference,
            existing_generation_id,
            requested_generation_id,
        } => (
            ApiError::new(
                409,
                code,
                "this reference is already claimed by a different Generation",
                false,
            ),
            PublishRefusal {
                reason: Some(
                    "publish under a new immutable reference or prune the existing reference first"
                        .to_owned(),
                ),
                reference: Some(reference),
                existing_generation_id: Some(existing_generation_id),
                requested_generation_id: Some(requested_generation_id),
            },
        ),
        PublishPreparedError::AmbiguousReference(reason) => (
            ApiError::new(
                409,
                code,
                "multiple prepared entries already claim this reference",
                false,
            ),
            PublishRefusal::reason(reason),
        ),
        PublishPreparedError::CompilerUnavailable(reason) => (
            ApiError::new(
                503,
                code,
                "local Generation compilation is not configured on this host",
                false,
            ),
            PublishRefusal::reason(reason),
        ),
        PublishPreparedError::CompileFailed(reason) => (
            ApiError::new(422, code, "local Generation compilation failed", false),
            PublishRefusal::reason(reason),
        ),
    };
    Response::new(
        api.status(),
        failure_body_with_result(operation, api, &detail),
    )
}
