//! `GET` and `PUT /v1/sandboxes/{id}/autosize`: a sandbox's sizing range, what it uses now, and
//! every change the controller made.

use serde::Deserialize;
use soma::InstanceId;

use super::{Policy, set, size_changed, view};
use crate::envelope::{ApiError, Envelope, render};
use crate::facade::SandboxFacade;
use crate::http::response::Response;
use crate::resources::resize_refusal;

/// What a `PUT` asks for: a range to keep the sandbox within, or `enabled: false` to stop.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AutosizeBody {
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub min_cpu: Option<u16>,
    #[serde(default)]
    pub max_cpu: Option<u16>,
    #[serde(default)]
    pub min_memory_mb: Option<u64>,
    #[serde(default)]
    pub max_memory_mb: Option<u64>,
}

/// Serves the route; `change` is a `PUT`.
///
/// # Errors
///
/// Returns a `400` for a range that is empty or names zero, a `404` for a sandbox this host does
/// not hold, a retryable `503` for one that could not be reached, a `501` for a range on one
/// whose backend cannot resize it, and a `409` for a range on one that is stopped.
///
/// A stopped sandbox keeps its range for its next start ([`super::tick`]), so the range can
/// still be read and turned off while it is stopped. Only setting a range needs the machine,
/// because a range is checked and defaulted against what that machine can do.
pub fn serve<F: SandboxFacade + ?Sized>(
    facade: &mut F,
    instance: &InstanceId,
    change: bool,
    body: &[u8],
) -> Result<Response, ApiError> {
    let body = change.then(|| serde_json::from_slice::<AutosizeBody>(body));
    if matches!(&body, Some(Ok(body)) if body.enabled == Some(false)) {
        // Before the host is asked: it answers callers in order, so a change decided meanwhile
        // would follow this question and be made after sizing was turned off.
        size_changed(instance);
    }
    let current = match facade.resize(instance, soma_local::ResizeRequest::default()) {
        Ok(current) => Some(current),
        // No machine, but the host still holds the sandbox: stopped, not gone.
        Err(soma_local::ResizeFailure::NotFound) if matches!(facade.holds(instance), Ok(true)) => {
            None
        }
        Err(failure) => return Err(resize_refusal(failure)),
    };
    if let Some(body) = body {
        let body = body
            .map_err(|_| ApiError::invalid("the request body is not a valid autosize document"))?;
        if body.enabled == Some(false) {
            set(instance, None);
        } else if let Some(current) = current {
            range(instance, &body, &current)?;
        } else {
            return Err(ApiError::new(
                409,
                "sandbox_not_running",
                "a range is set against the running machine; start the sandbox first, or send `enabled` as false to stop sizing it",
                false,
            ));
        }
    }
    Ok(Response::new(
        200,
        render(&Envelope::success(
            "sandbox.autosize",
            &view(instance),
            None,
        )),
    ))
}

/// Sets the range `body` names for a running machine whose size is `current`.
fn range(
    instance: &InstanceId,
    body: &AutosizeBody,
    current: &soma_local::ResizeOutcome,
) -> Result<(), ApiError> {
    if current.cpu.reason.is_some() && current.memory.reason.is_some() {
        // Nothing was asked of either dimension, so a reason on both is a machine that can
        // never be resized, and a range for it would be accepted and then never applied.
        return Err(ApiError::new(
            501,
            "unsupported_backend",
            "this sandbox's size cannot change while it runs",
            false,
        ));
    }
    // A range left out defaults to the whole of what the machine can do: from what it booted
    // with (memory) or one processor, up to its ceiling and its booted processors.
    let policy = Policy {
        min_cpu: body.min_cpu.unwrap_or(1),
        max_cpu: body.max_cpu.unwrap_or(current.cpu.booted),
        min_memory_mb: body.min_memory_mb.unwrap_or(current.memory.booted_mb),
        max_memory_mb: body.max_memory_mb.unwrap_or(current.memory.ceiling_mb),
    };
    if policy.min_cpu == 0
        || policy.min_cpu > policy.max_cpu
        || policy.min_memory_mb > policy.max_memory_mb
    {
        return Err(ApiError::invalid(
            "the range is empty: each minimum must be at least 1 and at most its maximum",
        ));
    }
    set(instance, Some(policy));
    Ok(())
}
