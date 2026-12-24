//! What a checkpoint failure answers on each route that can meet one (ADR 0093).

use soma_local::CheckpointFailure;

use crate::envelope::ApiError;

/// The refusal of a capture.
///
/// A paused machine, memory the guest kept and a volume that is not attached each have their own
/// code, because a caller does something different about each and none is cured by asking again.
/// `checkpoint_refused` is what is left: a cause the host did not name, which the next attempt
/// may not meet.
pub(super) fn capture(failure: CheckpointFailure) -> ApiError {
    match failure {
        CheckpointFailure::NotFound => ApiError::not_found(),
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
        CheckpointFailure::Paused => ApiError::new(
            409,
            "sandbox_paused",
            "the sandbox is paused; resume it before capturing a checkpoint",
            false,
        ),
        CheckpointFailure::MemoryPlugged => ApiError::new(
            409,
            "memory_plugged",
            "the guest kept memory added after boot; shrink it to its boot size first",
            false,
        ),
        CheckpointFailure::VolumeNotAttached => ApiError::new(
            409,
            "volume_not_attached",
            "the sandbox declares a durable volume that is not attached to it",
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

/// The refusal of a listing: the store is there and could not be read.
pub(crate) fn listing(_failure: CheckpointFailure) -> ApiError {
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

    /// Each named cause keeps the 409 the collapsed refusal had and gains its own code.
    #[test]
    fn a_capture_refusal_names_its_cause() {
        let code = |failure| {
            let error = capture(failure);
            (error.status(), error.body().code, error.body().retryable)
        };
        assert_eq!(
            code(CheckpointFailure::CaptureRefused),
            (409, "checkpoint_refused", false)
        );
        assert_eq!(
            code(CheckpointFailure::Paused),
            (409, "sandbox_paused", false)
        );
        assert_eq!(
            code(CheckpointFailure::MemoryPlugged),
            (409, "memory_plugged", false)
        );
        assert_eq!(
            code(CheckpointFailure::VolumeNotAttached),
            (409, "volume_not_attached", false)
        );
    }
}
