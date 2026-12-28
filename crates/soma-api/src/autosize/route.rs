//! `GET` and `PUT /v1/sandboxes/{id}/autosize`: a sandbox's sizing range, what it uses now, and
//! every change the controller made.

use serde::Deserialize;
use soma::InstanceId;

use super::{Policy, set, view};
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
/// not hold, a retryable `503` for one whose record or, for a range, machine could not be reached,
/// a `501` for a range on one whose backend cannot resize it, and a `409` for a range on one that
/// is stopped.
///
/// A stopped sandbox keeps its range for its next start ([`super::tick`]), so the range can
/// still be read and turned off while it is stopped or busy. Only setting a range needs the
/// machine, because a range is checked and defaulted against what that machine can do.
pub fn serve<F: SandboxFacade + ?Sized>(
    facade: &mut F,
    instance: &InstanceId,
    change: bool,
    body: &[u8],
) -> Result<Response, ApiError> {
    let body = change
        .then(|| serde_json::from_slice::<AutosizeBody>(body))
        .transpose()
        .map_err(|_| ApiError::invalid("the request body is not a valid autosize document"))?;
    match body {
        Some(body) if body.enabled != Some(false) => {
            match facade.resize(instance, soma_local::ResizeRequest::default()) {
                Ok(current) => range(instance, &body, &current)?,
                // No machine, but the host still holds the sandbox: stopped, not gone.
                Err(soma_local::ResizeFailure::NotFound)
                    if matches!(facade.holds(instance), Ok(true)) =>
                {
                    return Err(ApiError::new(
                        409,
                        "sandbox_not_running",
                        "a range is set against the running machine; start the sandbox first, or send `enabled` as false to stop sizing it",
                        false,
                    ));
                }
                Err(failure) => return Err(resize_refusal(failure)),
            }
        }
        // The answer is what is stored here, so the machine is not asked: its host answers one
        // caller at a time and would keep this one behind a running command. A change the
        // controller has already asked that host for may therefore still follow a turn-off.
        read_or_off => {
            held(facade, instance)?;
            if read_or_off.is_some() {
                set(instance, None);
            }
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

/// Refuses a sandbox this host does not hold, running or stopped.
fn held<F: SandboxFacade + ?Sized>(facade: &mut F, instance: &InstanceId) -> Result<(), ApiError> {
    match facade.holds(instance) {
        Ok(true) => Ok(()),
        Ok(false) => Err(resize_refusal(soma_local::ResizeFailure::NotFound)),
        Err(_) => Err(resize_refusal(soma_local::ResizeFailure::Unavailable)),
    }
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
