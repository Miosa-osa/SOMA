//! How the facade's typed failures become the ones this server reports.
//!
//! They live apart from the tool bodies because the mapping is the whole of the decision: a
//! caller reads only the kind, so anything collapsed here is information it can never recover.

use soma::{
    BackendFailureKind, FailurePhase, ManagedFailure, ManagedStateError, RunFailure,
    RunFailureKind, StateStoreFailureKind,
};

use crate::{RuntimeFailure, RuntimeFailureKind};

use super::results::{receipt, terminal_status};

pub(super) fn map_run_failure(failure: &RunFailure) -> RuntimeFailure {
    map_operation_failure(failure, clears_on_its_own)
}

/// Maps a failed stop, which differs from every other operation in one answer.
pub(super) fn map_stop_failure(failure: &ManagedFailure) -> RuntimeFailure {
    match failure {
        ManagedFailure::Operation(failure) => map_operation_failure(failure, stop_clears),
        other => map_managed_failure(other),
    }
}

/// Whether a failed stop could succeed when the identical stop is sent again.
///
/// A stop that finds a command whose process died releases the sandbox and reports the
/// interruption without recording itself. What it leaves is an ended Instance with its cleanup
/// complete, and the identical stop records that as stopped.
const fn stop_clears(kind: RunFailureKind) -> bool {
    matches!(kind, RunFailureKind::Interrupted) || clears_on_its_own(kind)
}

fn map_operation_failure(
    failure: &RunFailure,
    clears: fn(RunFailureKind) -> bool,
) -> RuntimeFailure {
    let kind = map_run_failure_kind(failure.kind());
    let Ok(receipt) = receipt(failure.receipt()) else {
        return RuntimeFailure::new(RuntimeFailureKind::Internal);
    };
    let mapped = if let (Some(output), Some(status)) = (
        failure.output(),
        terminal_status(*failure.receipt().terminal_status()),
    ) {
        RuntimeFailure::with_command_evidence(
            kind,
            receipt,
            status,
            output.stdout().to_vec(),
            output.stderr().to_vec(),
        )
    } else {
        RuntimeFailure::with_receipt(kind, receipt)
    };
    if clears(failure.kind()) {
        mapped
    } else {
        mapped.permanent()
    }
}

/// Whether what failed could be gone the next time the identical request is sent.
///
/// An interrupted command was recovered by releasing its sandbox, and evidence that broke the
/// contract is a defect, so neither is changed by asking again. A stop is the exception for the
/// first of them, and [`stop_clears`] says why.
const fn clears_on_its_own(kind: RunFailureKind) -> bool {
    match kind {
        // A launch a destroy or a stop claimed is over: the identical request is answered
        // with its failure.
        RunFailureKind::Interrupted
        | RunFailureKind::ObservationMismatch
        | RunFailureKind::LaunchClaimed => false,
        RunFailureKind::StateStore { kind } => store_clears_on_its_own(kind),
        _ => true,
    }
}

/// A contended lock and a store that is briefly unreachable clear. A record that is corrupt,
/// malformed, from another version, or at capacity stays that way.
const fn store_clears_on_its_own(kind: StateStoreFailureKind) -> bool {
    matches!(
        kind,
        StateStoreFailureKind::Conflict | StateStoreFailureKind::Unavailable
    )
}

pub(super) const fn map_store_failure(kind: StateStoreFailureKind) -> RuntimeFailure {
    let failure = RuntimeFailure::new(RuntimeFailureKind::Internal);
    if store_clears_on_its_own(kind) {
        failure
    } else {
        failure.permanent()
    }
}

pub(super) fn map_managed_failure(failure: &ManagedFailure) -> RuntimeFailure {
    match failure {
        ManagedFailure::Operation(failure) => map_run_failure(failure),
        ManagedFailure::State(state) => RuntimeFailure::new(match state {
            ManagedStateError::MachineNotFound => RuntimeFailureKind::NotFound,
            ManagedStateError::MachineAlreadyExists
            | ManagedStateError::MachineStopped
            | ManagedStateError::OperationConflict
            | ManagedStateError::RecoveryRequired
            | ManagedStateError::ReplayCapacityReached => RuntimeFailureKind::Conflict,
        }),
        ManagedFailure::StateStore(kind) => map_store_failure(*kind),
        // An operation that mints no receipt reports the backend kind directly, through the same
        // table a receipt-carrying backend failure goes through.
        ManagedFailure::Backend(kind) => {
            RuntimeFailure::new(map_run_failure_kind(RunFailureKind::Backend {
                phase: FailurePhase::Command,
                kind: *kind,
            }))
        }
        ManagedFailure::ReplayUnavailable(replay) => replay.receipt().map_or_else(
            || RuntimeFailure::new(RuntimeFailureKind::Conflict),
            |evidence| {
                receipt(evidence).map_or_else(
                    |_| RuntimeFailure::new(RuntimeFailureKind::Internal),
                    |receipt| RuntimeFailure::with_receipt(RuntimeFailureKind::Conflict, receipt),
                )
            },
        ),
    }
}

const fn map_run_failure_kind(kind: RunFailureKind) -> RuntimeFailureKind {
    match kind {
        // Whatever stopped a cleanup, a timeout included, it leaves a sandbox nobody proved gone.
        RunFailureKind::Backend {
            phase: FailurePhase::Cleanup,
            ..
        }
        | RunFailureKind::CleanupIncomplete => RuntimeFailureKind::CleanupIncomplete,
        RunFailureKind::Backend { kind, .. } => match kind {
            BackendFailureKind::Unsupported | BackendFailureKind::PreparedNotOffered => {
                RuntimeFailureKind::Unsupported
            }
            BackendFailureKind::Unavailable
            | BackendFailureKind::CapacityExhausted
            | BackendFailureKind::VolumeBusy
            | BackendFailureKind::PreparedPoolShort => RuntimeFailureKind::Unavailable,
            // Nothing was sent to the sandbox, so the identical call may be sent again.
            BackendFailureKind::MachineBusy => RuntimeFailureKind::Busy,
            BackendFailureKind::ResourceConflict
            | BackendFailureKind::SandboxPaused
            | BackendFailureKind::CheckpointIncompatible => RuntimeFailureKind::Conflict,
            BackendFailureKind::WorkloadRejected
            | BackendFailureKind::ShapeMisfit
            | BackendFailureKind::GuestAgentOutdated => RuntimeFailureKind::Rejected,
            BackendFailureKind::Timeout => RuntimeFailureKind::Timeout,
            BackendFailureKind::OutputLimit => RuntimeFailureKind::OutputLimit,
            BackendFailureKind::CleanupFailure => RuntimeFailureKind::CleanupIncomplete,
            BackendFailureKind::IsolationFailure | BackendFailureKind::GuestFailure => {
                RuntimeFailureKind::Internal
            }
        },
        RunFailureKind::TimedOut => RuntimeFailureKind::Timeout,
        RunFailureKind::OutputLimitExceeded => RuntimeFailureKind::OutputLimit,
        // A program the guest could not start is a request the caller can fix, in the same way
        // a request the machine would not take is, so both read as a rejection.
        RunFailureKind::SpawnFailed { .. } => RuntimeFailureKind::Rejected,
        RunFailureKind::LaunchClaimed => RuntimeFailureKind::Conflict,
        RunFailureKind::Interrupted
        | RunFailureKind::ObservationMismatch
        | RunFailureKind::StateStore { .. } => RuntimeFailureKind::Internal,
    }
}

#[cfg(test)]
#[path = "failure_tests.rs"]
mod tests;
