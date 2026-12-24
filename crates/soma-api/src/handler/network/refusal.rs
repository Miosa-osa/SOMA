//! The refusals of the egress window routes, in the runner's codes.

use soma_local::EgressSetFailure;

use crate::handler::ApiError;

const fn flip_failed() -> ApiError {
    ApiError::new(
        502,
        "egress_flip_failed",
        "the network rules could not be put in force; treat egress as unchanged for an open and \
         as possibly open for a close",
        false,
    )
}

/// The refusal a host failure is carried under, in the runner's codes.
pub(super) const fn refusal(failure: EgressSetFailure) -> ApiError {
    match failure {
        EgressSetFailure::NotFound => ApiError::new(
            404,
            "machine_not_found",
            "sandbox is not running on this host",
            false,
        ),
        EgressSetFailure::NotWindowed => ApiError::new(
            409,
            "egress_not_windowed",
            "this sandbox was not created with network.windowed, so its egress cannot be opened",
            false,
        ),
        EgressSetFailure::NotActive => ApiError::new(
            409,
            "egress_not_active",
            "the sandbox's network is not active yet",
            true,
        ),
        EgressSetFailure::FlipFailed => flip_failed(),
        EgressSetFailure::Unavailable => ApiError::new(
            503,
            "egress_unavailable",
            "the sandbox's host could not be reached to change its network",
            true,
        ),
    }
}
