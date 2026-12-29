use soma::{
    BackendFailureKind, ManagedFailure, ManagedStateError, RunFailure, RunFailureKind,
    StateStoreFailureKind,
};

use crate::envelope::ApiError;

pub(crate) mod answering;

pub use answering::{Answering, IN_PROGRESS_SINCE};

/// Whether the request being answered stated [`IN_PROGRESS_SINCE`] or a later version, and so
/// is sent the codes that version gave to conditions an earlier one answered otherwise.
///
/// Outside a request nothing stated a version, so this is false there.
#[must_use]
pub fn named_codes_known() -> bool {
    answering::since_in_progress()
}

/// Translates a facade managed failure into an HTTP refusal.
///
/// A code this table shares with the CLI's failure table means the same engine condition there. The
/// tables are not identical: this one names some conditions the CLI reports under a broader code,
/// words some messages for its own routes, and carries an HTTP status in place of the CLI's exit
/// code. A failed stop is translated by [`stop_error`].
#[must_use]
pub fn managed_error(failure: &ManagedFailure) -> ApiError {
    let error = refusal(failure);
    if let Some(line) = refusal_line(failure, error) {
        eprintln!("{line}");
    }
    error
}

/// The log line a refusal leaves, naming its cause; none for an absent resource.
///
/// A 5xx with nothing on the service's log could not be diagnosed after the fact, and neither
/// could a 4xx: a create refused as `workload_rejected` gives its caller one code for many
/// causes. A 404 is the answer to a poll for something already gone, so it would only be noise.
#[must_use]
pub fn refusal_line(failure: &ManagedFailure, error: ApiError) -> Option<String> {
    if error.status() == 404 {
        return None;
    }
    let cause = match failure {
        ManagedFailure::Operation(run) => format!(
            "{:?} on {:?} {}",
            run.kind(),
            run.receipt().operation(),
            run.receipt().instance_id().as_str()
        ),
        ManagedFailure::State(state) => format!("state {state:?}"),
        ManagedFailure::StateStore(kind) => format!("state store {kind:?}"),
        ManagedFailure::Backend(kind) => format!("backend {kind:?}"),
        ManagedFailure::ReplayUnavailable(_) => "replay unavailable".to_owned(),
    };
    Some(format!(
        "soma-api: answered {} {}: {cause}",
        error.status(),
        error.body().code
    ))
}

fn refusal(failure: &ManagedFailure) -> ApiError {
    match failure {
        ManagedFailure::Operation(failure) => run_error(failure),
        ManagedFailure::State(state) => state_error(*state),
        ManagedFailure::StateStore(kind) => state_store_error(*kind),
        // An operation that mints no receipt reports the backend kind directly; the mapping is
        // the same one a receipt-carrying backend failure goes through.
        ManagedFailure::Backend(kind) => backend_error(*kind),
        ManagedFailure::ReplayUnavailable(_) => ApiError::new(
            409,
            "replay_unavailable",
            "the operation completed but its full replay payload is unavailable",
            false,
        ),
    }
}

#[must_use]
pub fn run_error(failure: &RunFailure) -> ApiError {
    run_kind_error(failure.kind())
}

/// Translates a failed stop, which differs from every other operation in one answer.
///
/// A stop that finds a command whose process died releases the sandbox and reports the
/// interruption without recording itself; the identical stop sent again records it (ADR 0114).
#[must_use]
pub fn stop_error(failure: &RunFailure) -> ApiError {
    match failure.kind() {
        RunFailureKind::Interrupted => ApiError::new(
            502,
            "guest_interrupted",
            "a command was interrupted and its sandbox released before this stop was recorded; \
             send the stop again to record it",
            true,
        ),
        kind => run_kind_error(kind),
    }
}

fn run_kind_error(kind: RunFailureKind) -> ApiError {
    match kind {
        RunFailureKind::TimedOut => ApiError::new(
            504,
            "guest_timeout",
            "guest command exceeded its deadline",
            true,
        ),
        RunFailureKind::OutputLimitExceeded => ApiError::new(
            413,
            "output_limit",
            "guest output exceeded its declared allowance",
            false,
        ),
        // Finding it released the sandbox, so the same request sent again can only find none.
        RunFailureKind::Interrupted => ApiError::new(
            502,
            "guest_interrupted",
            "guest execution was interrupted and its sandbox released",
            false,
        ),
        RunFailureKind::SpawnFailed { .. } => ApiError::new(
            400,
            "guest_spawn_failed",
            "guest could not start the program, so no process ran",
            false,
        ),
        RunFailureKind::CleanupIncomplete => ApiError::new(
            500,
            "cleanup_incomplete",
            "sandbox cleanup could not be proven",
            false,
        ),
        RunFailureKind::ObservationMismatch => ApiError::new(
            500,
            "evidence_mismatch",
            "backend evidence violated the SOMA contract",
            false,
        ),
        // A destroy or a stop claimed the sandbox while this launch was building it. The launch
        // is over and the identical request is answered with its failure, so this is the settled
        // refusal under the code that already names one, never something to send again.
        RunFailureKind::LaunchClaimed => ApiError::new(
            409,
            "state_conflict",
            "a destroy or a stop claimed the sandbox while it was launching; the launch was \
             rolled back",
            false,
        ),
        RunFailureKind::StateStore { kind } => state_store_error(kind),
        RunFailureKind::Backend { kind, .. } => backend_error(kind),
    }
}

fn backend_error(kind: BackendFailureKind) -> ApiError {
    match kind {
        BackendFailureKind::Unsupported => ApiError::new(
            501,
            "unsupported_backend",
            "backend operation is unsupported",
            false,
        ),
        BackendFailureKind::VolumeBusy if named_codes_known() => answering::volume_busy(),
        BackendFailureKind::MachineBusy => answering::machine_busy(),
        // Not retryable: a capability this host does not have does not appear because a caller
        // asked again. Clearing it takes operator action, and a client that reads `retryable`
        // as permission to keep asking would loop forever.
        BackendFailureKind::Unavailable | BackendFailureKind::VolumeBusy => ApiError::new(
            503,
            "backend_unavailable",
            "backend capability is unavailable",
            false,
        ),
        BackendFailureKind::CheckpointIncompatible => ApiError::new(
            409,
            "checkpoint_incompatible",
            "this checkpoint requires a compatible host",
            false,
        ),
        BackendFailureKind::SandboxPaused => {
            ApiError::new(409, "sandbox_paused", "the sandbox is paused", false)
        }
        BackendFailureKind::ResourceConflict => ApiError::new(
            409,
            "resource_conflict",
            "requested host resource is already in use",
            false,
        ),
        BackendFailureKind::WorkloadRejected => {
            ApiError::new(400, "workload_rejected", "workload was rejected", false)
        }
        BackendFailureKind::ShapeMisfit => ApiError::new(
            422,
            "generation_does_not_fit",
            "the requested shape does not fit the Generation: its vCPUs, its boot memory and \
             memory ceiling (GET /v1/prepared), or its disk",
            false,
        ),
        // Retryable, and not a 400: the request is sound, the host is full now, and a caller
        // with other hosts places it there.
        BackendFailureKind::CapacityExhausted => ApiError::new(
            503,
            "capacity_exhausted",
            "this host has no room for the sandbox now",
            true,
        ),
        // A conflict with the host's state and not a fault of the request: nothing was built,
        // and the pool refills on its own, so it is retryable here later or elsewhere now.
        BackendFailureKind::PreparedPoolShort => ApiError::new(
            409,
            "prepared_pool_short",
            "no prepared machine is ready for this shape, and the create required one",
            true,
        ),
        // Not retryable, for the reason `Unavailable` is not: no pool was consulted, so nothing
        // a refill changes would let this host serve the same request (ADR 0102).
        BackendFailureKind::PreparedNotOffered => ApiError::new(
            422,
            "prepared_not_offered",
            "this host always builds this request on demand, and the create required a \
             prepared machine",
            false,
        ),
        BackendFailureKind::GuestAgentOutdated => ApiError::new(
            422,
            "guest_agent_outdated",
            "the sandbox's guest agent carries arguments of at most 4096 bytes; capture its \
             Generation again with a newer agent to run this command",
            false,
        ),
        BackendFailureKind::Timeout => run_kind_error(RunFailureKind::TimedOut),
        BackendFailureKind::OutputLimit => run_kind_error(RunFailureKind::OutputLimitExceeded),
        BackendFailureKind::CleanupFailure => run_kind_error(RunFailureKind::CleanupIncomplete),
        BackendFailureKind::IsolationFailure | BackendFailureKind::GuestFailure => ApiError::new(
            502,
            "backend_failure",
            "sandbox backend operation failed",
            true,
        ),
    }
}

/// The refusal one durable state store condition reports.
///
/// Only a lock another caller holds and a momentarily unreachable store clear on their own. A
/// corrupt, malformed, unknown-version, or full record does not, and marking those retryable
/// invites a loop that cannot end.
fn state_store_error(kind: StateStoreFailureKind) -> ApiError {
    ApiError::new(
        500,
        "state_store_failure",
        "durable state operation failed",
        matches!(
            kind,
            StateStoreFailureKind::Conflict | StateStoreFailureKind::Unavailable
        ),
    )
}

fn state_error(kind: ManagedStateError) -> ApiError {
    match kind {
        ManagedStateError::MachineNotFound => ApiError::new(
            404,
            "machine_not_found",
            "sandbox instance was not found",
            false,
        ),
        // The record is between two states: a launch, a command or a teardown holds it, or one
        // was left unfinished. That is neither absence nor a settled refusal, so it has its own
        // code and is retryable; a caller that reads it as final would release a sandbox that
        // is about to exist. A destroy is what ends a launch nothing will finish (ADR 0091).
        ManagedStateError::RecoveryRequired if answering::since_in_progress() => ApiError::new(
            409,
            "operation_in_progress",
            "the sandbox is between states: a launch, a command or a teardown has not finished; \
             ask again, or destroy the sandbox to abandon it",
            true,
        ),
        // The same condition for a caller that stated an API version before the code existed,
        // or none, and outside any request: it is answered as that version answered it, with
        // the settled refusals.
        ManagedStateError::RecoveryRequired
        | ManagedStateError::MachineAlreadyExists
        | ManagedStateError::MachineStopped
        | ManagedStateError::OperationConflict
        | ManagedStateError::ReplayCapacityReached => ApiError::new(
            409,
            "state_conflict",
            "sandbox state rejected the operation",
            false,
        ),
    }
}

#[cfg(test)]
mod logging_tests;
