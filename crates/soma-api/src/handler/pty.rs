//! The terminal routes.

use soma::{ManagedFailure, StateStoreFailureKind};

use super::{optional_body, success};
use crate::{
    capability::MissingCapability,
    envelope::ApiError,
    facade::SandboxFacade,
    failure::managed_error,
    http::response::Response,
    route::TerminalOperation,
    terminal::{TerminalBody, TerminalReport},
};

/// What a terminal call that bounded its wait for the sandbox answers when the wait ran out.
///
/// The sandbox was not addressed, so nothing was typed, read or resized, and the same call may be
/// sent again. It is its own code because `sandbox_busy` says the caller has too many requests in
/// flight, and this says another operation, most often a command, is using the sandbox.
const TURN_BUSY: ApiError = ApiError::new(
    429,
    "turn_busy",
    "another operation held the sandbox for the whole of turn_wait_ms; nothing was done, retry",
    true,
);

/// Serves one terminal operation, or reports the backend that cannot hold a session for it.
///
/// A backend answering `Unsupported` here is not failing: it has no machine a second request
/// could address, so a session opened by the first one would not exist by the time the second
/// arrived. That is exactly what the missing capability names.
pub(super) fn serve<F: SandboxFacade + ?Sized>(
    facade: &mut F,
    instance_id: soma::InstanceId,
    terminal_operation: TerminalOperation,
    body: &[u8],
) -> Result<Response, ApiError> {
    let request =
        optional_body::<TerminalBody>(body)?.into_facade(instance_id, terminal_operation)?;
    let bounded = request.turn_wait().is_some();
    let outcome = facade.terminal(request).map_err(|failure| match failure {
        ManagedFailure::Backend(soma::BackendFailureKind::Unsupported) => {
            MissingCapability::GuestTerminalSession.error()
        }
        // The store reports a turn it could not take in time as a conflict, and only a request
        // that bounded its wait can meet one here: the operation itself writes no record.
        ManagedFailure::StateStore(StateStoreFailureKind::Conflict) if bounded => TURN_BUSY,
        other => managed_error(&other),
    })?;
    let report = TerminalReport::new(outcome.instance_id, outcome.operation, &outcome.answer);
    Ok(success(200, "sandbox.terminal", &report, None))
}
