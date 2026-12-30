//! What a checkpoint failure answers on each route that can meet one (ADR 0093).

use soma::{ManagedFailure, ManagedStateError};
use soma_local::CheckpointFailure;

use crate::{
    envelope::ApiError,
    failure::{managed_error, named_codes_known},
};

const PAUSED: &str = "the sandbox is paused; resume it before capturing a checkpoint";
const MEMORY_PLUGGED: &str =
    "the guest kept memory added after boot; shrink it to its boot size first";
const VOLUME_NOT_ATTACHED: &str =
    "the sandbox declares a durable volume that is not attached to it";

/// The refusal of a capture.
///
/// A paused machine, memory the guest kept and a volume that is not attached each have their own
/// code, because a caller does something different about each and none is cured by asking again.
/// `checkpoint_refused` is what is left: a cause the host did not name, which the next attempt
/// may not meet.
///
/// The three named codes are sent only to a request that stated the API version that added them.
/// Every other caller is answered `checkpoint_refused`, as it was for the same three causes
/// before they had codes, with the cause in the message.
pub(super) fn capture(failure: CheckpointFailure) -> ApiError {
    match failure {
        CheckpointFailure::NotFound => {
            managed_error(&ManagedFailure::State(ManagedStateError::MachineNotFound))
        }
        CheckpointFailure::Unsupported => ApiError::new(
            409,
            "checkpoint_unsupported",
            "checkpoint capture is unavailable for this sandbox",
            false,
        ),
        CheckpointFailure::CaptureRefused => ApiError::new(
            409,
            "checkpoint_refused",
            "the sandbox did not meet checkpoint capture requirements",
            false,
        ),
        CheckpointFailure::Paused => named("sandbox_paused", PAUSED),
        CheckpointFailure::MemoryPlugged => named("memory_plugged", MEMORY_PLUGGED),
        CheckpointFailure::VolumeNotAttached => named("volume_not_attached", VOLUME_NOT_ATTACHED),
        CheckpointFailure::ExtraVolumesAttached => ApiError::new(
            409,
            "extra_volumes_attached",
            "one or more extra data volumes are attached; detach them before capturing a checkpoint",
            false,
        ),
        CheckpointFailure::Storage => ApiError::new(
            503,
            "checkpoint_storage_unavailable",
            "the host did not confirm checkpoint publication",
            true,
        ),
        CheckpointFailure::Unconfirmed => ApiError::new(
            503,
            "checkpoint_unconfirmed",
            "the host did not confirm the sandbox state",
            true,
        ),
    }
}

/// A capture refused for a cause that has a code of its own for the callers that know it.
fn named(code: &'static str, cause: &'static str) -> ApiError {
    let code = if named_codes_known() {
        code
    } else {
        "checkpoint_refused"
    };
    ApiError::new(409, code, cause, false)
}

/// The refusal of a discard.
pub(crate) fn discard(failure: CheckpointFailure) -> ApiError {
    match failure {
        CheckpointFailure::Unsupported => ApiError::new(
            409,
            "checkpoint_discard_unsupported",
            "checkpoint storage is unavailable",
            false,
        ),
        CheckpointFailure::CaptureRefused => ApiError::new(
            409,
            "checkpoint_identity_mismatch",
            "checkpoint receipt identity did not match",
            false,
        ),
        _ => ApiError::new(
            503,
            "checkpoint_discard_unconfirmed",
            "the host did not confirm checkpoint removal",
            true,
        ),
    }
}

/// The refusal of a listing: the facade cannot list checkpoints at all, which asking again does
/// not change, or the store is there and could not be read.
pub(crate) fn listing(failure: CheckpointFailure) -> ApiError {
    if failure == CheckpointFailure::Unsupported {
        return ApiError::new(
            409,
            "checkpoint_unsupported",
            "this service cannot list the sandbox's checkpoints, so it cannot say there are none",
            false,
        );
    }
    ApiError::new(
        503,
        "checkpoint_storage_unavailable",
        "the host could not read its published checkpoints",
        true,
    )
}

#[cfg(test)]
mod tests {
    use super::{CheckpointFailure, capture};
    use crate::{
        failure::Answering,
        http::request::{Method, Request},
        version::API_VERSION_HEADER,
    };

    /// Outside a request, as for a caller that stated no version, each cause is answered with
    /// the code it had before it was named. Inside a request that states the version that named
    /// them, each has its own code, with the status and `retryable` it always had.
    #[test]
    fn a_capture_refusal_names_its_cause_to_a_caller_that_knows_the_names() {
        let code = |failure| {
            let error = capture(failure);
            (error.status(), error.body().code, error.body().retryable)
        };
        let causes = [
            (CheckpointFailure::Paused, "sandbox_paused"),
            (CheckpointFailure::MemoryPlugged, "memory_plugged"),
            (CheckpointFailure::VolumeNotAttached, "volume_not_attached"),
        ];
        for (cause, _) in causes {
            assert_eq!(code(cause), (409, "checkpoint_refused", false));
        }
        let headers = vec![(API_VERSION_HEADER.to_owned(), "1.18".to_owned())];
        let request = Request::from_parts(
            Method::Post,
            "/v1/sandboxes".to_owned(),
            headers,
            Vec::new(),
        );
        let answering = Answering::request(&request);
        for (cause, named) in causes {
            assert_eq!(code(cause), (409, named, false));
        }
        assert_eq!(
            code(CheckpointFailure::CaptureRefused),
            (409, "checkpoint_refused", false)
        );
        drop(answering);
    }
}
