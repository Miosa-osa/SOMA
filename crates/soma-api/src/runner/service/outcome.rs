//! What one failed request answers with.
//!
//! The mapping is the whole of the decision here, so it lives apart from the requests it
//! answers: a caller reads only the status and the code, and anything collapsed into a blanket
//! arm is information it can never recover. The rule the table encodes is that only a machine
//! which is genuinely gone is an agent outage.

use soma::{
    BackendFailureKind, FailurePhase, ManagedFailure, ManagedStateError, RunFailureKind,
    TerminalStatus,
};

use crate::runner::public_wire::PlatformError;

use crate::runner::sandboxes::{LaunchFailure, Unavailable};

use super::RunnerResponse;

/// The exit code one terminal status reports, when it is one a caller reads as a result.
///
/// A command a signal ended has no exit code of its own, so it takes the one every shell reports
/// for it: 128 above the signal. A backend that could not name the signal leaves the bare 128,
/// which still says the command was killed rather than that it exited. Every other status
/// describes a command that produced no result, and the failure carrying it says which.
pub(super) const fn exit_code(status: TerminalStatus) -> Option<i32> {
    match status {
        TerminalStatus::Exited { code } => Some(code),
        TerminalStatus::Signaled { signal } => Some(match signal {
            Some(signal) => 128 + signal,
            None => 128,
        }),
        TerminalStatus::TimedOut
        | TerminalStatus::OutputLimitExceeded
        | TerminalStatus::Failed
        | TerminalStatus::Ready
        | TerminalStatus::Stopped
        | TerminalStatus::Inspected { .. }
        | TerminalStatus::Destroyed
        | TerminalStatus::Suspended => None,
    }
}

/// The platform error one failed command answers with.
///
/// Only a machine that is genuinely gone is an agent outage. A request the runner or the machine
/// refused is a refusal, and answering one as `AGENT_UNAVAILABLE` told the caller to retry a
/// request that could never succeed while the sandbox it was aimed at had already been released.
pub(super) fn failure_error(failure: &ManagedFailure) -> PlatformError {
    match failure {
        ManagedFailure::State(ManagedStateError::MachineNotFound) => {
            PlatformError::sandbox_not_found()
        }
        ManagedFailure::State(ManagedStateError::MachineStopped) => {
            PlatformError::sandbox_not_running()
        }
        ManagedFailure::Operation(failure) => run_failure_error(failure.kind()),
        ManagedFailure::Backend(kind) => backend_failure_error(*kind),
        _ => PlatformError::agent_unavailable(),
    }
}

/// The platform error one command outcome the engine named answers with.
///
/// Every outcome here came from the guest agent, which kills and reaps a command's process group
/// before it reports the command, or is the machine refusing the invocation outright. The engine
/// keeps the sandbox behind all of them, so each answer says so: none of these may send a caller
/// back to retry a sandbox that is no longer there, and none of them is the agent being gone.
/// A code names the outcome the caller can act on, and `sandbox_alive` states the fact the
/// caller would otherwise have to guess at after a failure with an exit code missing.
pub(super) fn run_failure_error(kind: RunFailureKind) -> PlatformError {
    match kind {
        RunFailureKind::TimedOut => alive(
            504,
            "EXEC_TIMEOUT",
            "the command was stopped at its deadline; the sandbox is still running",
            serde_json::json!(null),
        ),
        RunFailureKind::OutputLimitExceeded => alive(
            413,
            "EXEC_OUTPUT_LIMIT",
            "the command reached its output allowance and was stopped; the sandbox is still running",
            serde_json::json!(null),
        ),
        RunFailureKind::SpawnFailed { errno } => alive(
            400,
            "EXEC_SPAWN_FAILED",
            "the sandbox's /bin/sh could not be started, or could not enter the working directory \
             the command names, so no process ran; the sandbox is still running",
            serde_json::json!({"errno": errno}),
        ),
        // The machine refused the one command, or the runtime did for it; the engine kept both.
        RunFailureKind::Backend {
            phase: FailurePhase::Command,
            kind: BackendFailureKind::WorkloadRejected,
        } => alive(
            400,
            "WORKLOAD_REJECTED",
            "the command was refused before a process started; check the user, program, arguments, \
             environment and working directory it names; the sandbox is still running",
            serde_json::json!(null),
        ),
        RunFailureKind::Backend { kind, .. } => backend_failure_error(kind),
        _ => PlatformError::agent_unavailable(),
    }
}

/// One command outcome that the sandbox survived.
///
/// `details` is merged into the answer's own details so each refusal can name the field it is
/// about, which is what makes a refusal fixable rather than merely final.
fn alive(
    status: u16,
    code: &'static str,
    message: &str,
    details: serde_json::Value,
) -> PlatformError {
    let mut details = match details {
        serde_json::Value::Object(fields) => fields,
        _ => serde_json::Map::new(),
    };
    details.insert("sandbox_alive".to_owned(), serde_json::Value::Bool(true));
    PlatformError::new(status, code, message, false)
        .with_details(serde_json::Value::Object(details))
}

/// The platform error one backend refusal answers with.
///
/// These three are properties of the request rather than of the machine: a workload the sandbox
/// runtime will not take, a second operation against a sandbox already running one, and an
/// operation this backend does not serve. Each is answered by its own code so a caller can tell
/// them apart, and none of them is retryable because asking again changes none of them.
fn backend_failure_error(kind: BackendFailureKind) -> PlatformError {
    match kind {
        BackendFailureKind::WorkloadRejected => PlatformError::new(
            400,
            "WORKLOAD_REJECTED",
            "the sandbox runtime refused this request",
            false,
        ),
        BackendFailureKind::ShapeMisfit => PlatformError::new(
            422,
            "GENERATION_DOES_NOT_FIT",
            "the requested shape does not fit the sandbox's Generation",
            false,
        ),
        // The request is sound and the host is full now, so it is retryable elsewhere.
        BackendFailureKind::CapacityExhausted => PlatformError::new(
            503,
            "CAPACITY_EXHAUSTED",
            "this host has no room for the sandbox now",
            true,
        ),
        // The one refusal whose cause is the sandbox rather than the request: its agent predates
        // the argument bound, so the caller is told what fixes it, and that the sandbox stays.
        BackendFailureKind::GuestAgentOutdated => alive(
            422,
            "GUEST_AGENT_OUTDATED",
            &format!(
                "this sandbox's guest agent carries arguments of at most {} bytes, so the command \
                 was not sent; its Generation must be captured again with a newer agent",
                soma_guest::LEVEL_TWO_ARGUMENT_BYTES
            ),
            serde_json::json!({
                "field": "argument",
                "limit": soma_guest::LEVEL_TWO_ARGUMENT_BYTES,
            }),
        ),
        BackendFailureKind::CheckpointIncompatible => PlatformError::new(
            409,
            "CHECKPOINT_INCOMPATIBLE",
            "this checkpoint requires a compatible host",
            false,
        ),
        // Nothing was done, so it is retryable whatever it would have done. It does not say that
        // the sandbox is alive: a machine host that died while this waited is answered so too.
        BackendFailureKind::MachineBusy => PlatformError::new(
            429,
            "SANDBOX_BUSY",
            "the sandbox's machine could not take the request now; nothing was done, retry",
            true,
        ),
        BackendFailureKind::SandboxPaused => alive(
            409,
            "SANDBOX_PAUSED",
            "the sandbox is paused",
            serde_json::Value::Null,
        ),
        BackendFailureKind::ResourceConflict => PlatformError::new(
            409,
            "RESOURCE_CONFLICT",
            "the sandbox is already running another operation",
            false,
        ),
        BackendFailureKind::Unsupported => PlatformError::new(
            501,
            "BACKEND_UNSUPPORTED",
            "the sandbox runtime does not serve this request",
            false,
        ),
        // The runner's create never requires a prepared machine, and its restore and fork, the
        // launches that copy a volume, are answered by `crate::failure`, so neither is met here.
        BackendFailureKind::VolumeBusy
        | BackendFailureKind::PreparedPoolShort
        | BackendFailureKind::PreparedNotOffered
        | BackendFailureKind::Unavailable
        | BackendFailureKind::IsolationFailure
        | BackendFailureKind::GuestFailure
        | BackendFailureKind::Timeout
        | BackendFailureKind::OutputLimit
        | BackendFailureKind::CleanupFailure => PlatformError::agent_unavailable(),
    }
}

/// The answer for a command that cannot start on the sandbox it named.
pub(super) fn command_refusal(unavailable: &Unavailable) -> RunnerResponse {
    match unavailable {
        Unavailable::NotFound | Unavailable::Overdue => {
            RunnerResponse::platform(&PlatformError::sandbox_not_found())
        }
        Unavailable::Busy => RunnerResponse::platform(&PlatformError::exec_busy()),
        Unavailable::Ending => RunnerResponse::platform(&PlatformError::destroy_busy()),
        Unavailable::Destroyed(..) => {
            RunnerResponse::platform(&PlatformError::sandbox_not_running())
        }
        Unavailable::LaunchFailed(failure) => launch_failed(*failure),
    }
}

/// The answer for a launch that failed after its create had already answered.
///
/// This is the one answer in this module that is not an error envelope: the create's own failure
/// is not a `PlatformError`, it is the fixed body `create_unavailable` sends, and a caller that
/// reads this failure must read the same bytes a caller of the synchronous create reads. The
/// status and the code are the create's, which is what the caller acts on.
pub(super) fn launch_failed(failure: LaunchFailure) -> RunnerResponse {
    match failure {
        // The engine's own code names what it refused in the operator's log; the caller reads the
        // create's answer, not the engine's internals.
        LaunchFailure::Unavailable { code } => {
            eprintln!("soma-api: runner create failed: {code}");
            RunnerResponse::create_unavailable()
        }
        LaunchFailure::Busy => RunnerResponse::runtime_busy(),
    }
}
