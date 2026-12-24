use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, atomic::AtomicUsize},
};

use soma::{
    BackendFailure, BackendFailureKind, CleanupMethod, CleanupReason, GenerationId, OciDigest,
    OciPlatform, WorkloadIdentity,
};

use super::{CallGate, Mode, TestBackend};

#[allow(
    dead_code,
    reason = "shared gated backend variants are used by selected integration tests"
)]
impl TestBackend {
    pub fn new(mode: Mode) -> (Self, Arc<Mutex<Vec<&'static str>>>) {
        let calls = Arc::new(Mutex::new(Vec::new()));
        (
            Self {
                mode,
                calls: Arc::clone(&calls),
                execute_gate: None,
                launch_gate: None,
                cleanup_gate: None,
                files: Arc::new(Mutex::new(BTreeMap::new())),
                terminal: Arc::new(Mutex::new(None)),
                executions: Arc::new(AtomicUsize::new(0)),
            },
            calls,
        )
    }

    pub fn with_execute_gate(mut self) -> (Self, CallGate) {
        let gate = CallGate::new();
        self.execute_gate = Some(gate.clone());
        (self, gate)
    }

    /// Holds every launch inside the backend, after the engine recorded its intent.
    pub fn with_launch_gate(mut self) -> (Self, CallGate) {
        let gate = CallGate::new();
        self.launch_gate = Some(gate.clone());
        (self, gate)
    }

    pub fn with_cleanup_gate(mut self) -> (Self, CallGate) {
        let gate = CallGate::new();
        self.cleanup_gate = Some(gate.clone());
        (self, gate)
    }

    pub(super) fn record(&self, name: &'static str) {
        self.calls.lock().expect("call log poisoned").push(name);
    }

    /// A volume store that is away the first time it is asked, and that then refuses for good, as
    /// over a disk something else had since.
    pub(super) fn settled(&self) -> Result<(), BackendFailure> {
        self.record("settle");
        if self.mode != Mode::VolumeStoreAway {
            return Ok(());
        }
        let kind = if self.count("settle") == 1 {
            BackendFailureKind::VolumeBusy
        } else {
            BackendFailureKind::WorkloadRejected
        };
        Err(BackendFailure::new(kind, 0))
    }

    pub(super) fn checkpoint_checked(&self) -> Result<(), BackendFailure> {
        if self.mode == Mode::CheckpointGone {
            Err(BackendFailure::new(BackendFailureKind::WorkloadRejected, 0))
        } else {
            Ok(())
        }
    }

    pub(super) fn cleanup_failure(&self) -> Result<(), BackendFailure> {
        let occurred_at = match self.mode {
            Mode::CleanupFailureTimeRegression => 35,
            Mode::CleanupFailure => 75,
            Mode::CleanupFailsOnce if self.count("cleanup") == 1 => 75,
            _ => return Ok(()),
        };
        Err(BackendFailure::new(
            BackendFailureKind::CleanupFailure,
            occurred_at,
        ))
    }

    pub(super) fn count(&self, name: &str) -> usize {
        let calls = self.calls.lock().expect("call log poisoned");
        calls.iter().filter(|c| **c == name).count()
    }
}

/// How this fixture says it released a machine it was asked to for `reason`.
pub(super) fn cleanup_method(mode: Mode, reason: CleanupReason) -> CleanupMethod {
    match reason {
        CleanupReason::GracefulStop if mode == Mode::GracefulFallback => {
            CleanupMethod::GracefulThenForced
        }
        CleanupReason::GracefulStop => CleanupMethod::Graceful,
        CleanupReason::RunCompleted
        | CleanupReason::Rollback
        | CleanupReason::ForcedDestroy
        | CleanupReason::UncertainCommandTermination
        | CleanupReason::Suspended => CleanupMethod::Forced,
    }
}

pub(super) fn workload() -> WorkloadIdentity {
    WorkloadIdentity::new(
        OciDigest::parse("sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
            .expect("valid digest"),
        OciPlatform::linux_arm64(),
        Some(GenerationId::new(format!("sha256:{}", "3".repeat(64))).expect("valid generation")),
    )
}
