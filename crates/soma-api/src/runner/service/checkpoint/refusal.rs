//! What a checkpoint failure answers on the runner's checkpoint routes.

use serde_json::json;
use soma_local::CheckpointFailure;

use crate::runner::public_wire::PlatformError;

use super::super::RunnerResponse;

pub(super) fn checkpoint_not_found() -> RunnerResponse {
    RunnerResponse::platform(&PlatformError::new(
        404,
        "CHECKPOINT_NOT_FOUND",
        "checkpoint not found",
        false,
    ))
}

/// A capture the host refused, with the cause it named in `details.cause` and in the message.
///
/// The code stays `checkpoint_refused` whatever the cause. A request to the runner states no API
/// version, so there is nothing to tell a caller that knows the named causes from one written
/// when every refused capture answered this one code, and a code such a caller has never seen
/// is not an addition to it (ADR 0091, ADR 0093). `details` is one, and carries the cause under
/// the name the loopback listener gives it as a code to the callers that state 1.18.
fn capture_refused(cause: Option<(&'static str, &'static str)>) -> PlatformError {
    let unnamed = "the sandbox did not meet checkpoint capture requirements";
    let message = cause.map_or(unnamed, |(_, message)| message);
    let refused = PlatformError::new(409, "checkpoint_refused", message, false);
    match cause {
        Some((cause, _)) => refused.with_details(json!({"cause": cause})),
        None => refused,
    }
}

pub(super) fn checkpoint_error(failure: CheckpointFailure) -> RunnerResponse {
    let error = match failure {
        CheckpointFailure::NotFound => PlatformError::sandbox_not_found(),
        CheckpointFailure::Unsupported => PlatformError::new(
            409,
            "checkpoint_unsupported",
            "checkpoint capture is unavailable for this sandbox",
            false,
        ),
        CheckpointFailure::CaptureRefused => capture_refused(None),
        CheckpointFailure::Paused => {
            capture_refused(Some(("sandbox_paused", "the sandbox is paused")))
        }
        CheckpointFailure::MemoryPlugged => capture_refused(Some((
            "memory_plugged",
            "the guest kept memory added after boot",
        ))),
        CheckpointFailure::VolumeNotAttached => capture_refused(Some((
            "volume_not_attached",
            "the sandbox's durable volume is not attached",
        ))),
        CheckpointFailure::ExtraVolumesAttached => capture_refused(Some((
            "extra_volumes_attached",
            "one or more extra data volumes are attached; detach them before capturing a checkpoint",
        ))),
        CheckpointFailure::Storage => PlatformError::new(
            503,
            "checkpoint_storage_unavailable",
            "the host did not confirm checkpoint publication",
            true,
        ),
        CheckpointFailure::Unconfirmed => PlatformError::new(
            503,
            "checkpoint_unconfirmed",
            "the host did not confirm the sandbox state",
            true,
        ),
    };
    RunnerResponse::platform(&error)
}

pub(super) fn discard_error(failure: CheckpointFailure) -> RunnerResponse {
    let error = match failure {
        CheckpointFailure::NotFound => return checkpoint_not_found(),
        CheckpointFailure::Unsupported => PlatformError::new(
            409,
            "checkpoint_discard_unsupported",
            "checkpoint storage is unavailable",
            false,
        ),
        CheckpointFailure::CaptureRefused => PlatformError::new(
            409,
            "checkpoint_identity_mismatch",
            "checkpoint receipt identity did not match",
            false,
        ),
        _ => PlatformError::new(
            503,
            "checkpoint_discard_unconfirmed",
            "the host did not confirm checkpoint removal",
            true,
        ),
    };
    RunnerResponse::platform(&error)
}
