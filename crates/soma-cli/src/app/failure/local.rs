//! What this host reports of itself rather than of the guest.
//!
//! None of these is an answer from a sandbox. They are the runtime failing to open, a capability
//! the selected backend does not have, a shape the Generation cannot give, a command whose host
//! process died, and a cleanup nobody could prove.

use soma_local::LocalFailureKind;

use crate::{exit::ProcessExit, model::FailureBody, model::Response};

use super::super::Execution;
use super::state_store_retryable;

pub(in crate::app) fn local_failure(command: &'static str, kind: LocalFailureKind) -> Execution {
    let (body, exit) = match kind {
        LocalFailureKind::InvalidConfiguration => (
            FailureBody::new(
                "invalid_configuration",
                "local runtime configuration is invalid",
                false,
            ),
            ProcessExit::InvalidInput,
        ),
        LocalFailureKind::UnsupportedTarget => (
            FailureBody::new(
                "unsupported_backend",
                "local backend is unsupported on this host",
                false,
            ),
            ProcessExit::UnsupportedBackend,
        ),
        LocalFailureKind::BackendUnavailable => (
            FailureBody::new(
                "backend_unavailable",
                "local isolation backend is unavailable",
                false,
            ),
            ProcessExit::CapabilityUnavailable,
        ),
        LocalFailureKind::StateStore(kind) => (
            FailureBody::new(
                "state_store_failure",
                "durable state store could not be opened",
                state_store_retryable(kind),
            ),
            ProcessExit::Software,
        ),
    };
    Execution {
        response: Response::failure(command, body),
        exit,
    }
}

/// What a launch reports on a backend that cannot host a Machine past this process.
///
/// `CapabilityUnavailable` rather than a backend failure: nothing failed, and nothing was
/// started. The capability the `machine` surface is built on does not exist on this backend yet,
/// and `soma run` is the one that does.
pub(in crate::app) fn not_hosted(command: &'static str) -> Execution {
    Execution {
        response: Response::failure(
            command,
            FailureBody::new(
                "machine_not_hosted",
                "this backend hosts a machine only inside the launching process, so a launched \
                 instance identity would not survive this command; use `soma run` for a \
                 single-process sandbox",
                false,
            ),
        ),
        exit: ProcessExit::CapabilityUnavailable,
    }
}

/// A shape the Generation cannot give: its own code, so a caller can tell it from every other
/// rejected request.
pub(super) fn shape_misfit() -> (FailureBody, ProcessExit) {
    (
        FailureBody::new(
            "generation_does_not_fit",
            "the requested shape does not fit the Generation",
            false,
        ),
        ProcessExit::InvalidInput,
    )
}

/// A command whose process died under it, found by the operation that came next.
///
/// Recovering it released the sandbox, so sending the same request again can only find none, and
/// no guest exit status was ever read, so this is not a command that exited nonzero.
pub(super) const fn interrupted() -> (FailureBody, ProcessExit) {
    (
        FailureBody::new(
            "guest_interrupted",
            "guest execution was interrupted and its sandbox released",
            false,
        ),
        ProcessExit::BackendFailure,
    )
}

/// A sandbox that may still be there, whatever its cleanup failed on.
pub(super) const fn cleanup_incomplete() -> (FailureBody, ProcessExit) {
    (
        FailureBody::new(
            "cleanup_incomplete",
            "sandbox cleanup could not be proven",
            false,
        ),
        ProcessExit::CleanupUncertain,
    )
}
