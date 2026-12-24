use crate::{
    CleanupEvidence, MeasurementClass, Milestone, MilestoneKind, Observation,
    ObservationUnavailable, OperationKind, StateStore, TerminalStatus, WorkloadEvidence,
};

use crate::engine::{
    Engine, ManagedFailure, RunFailureKind,
    machine_state::{ActiveMachine, DurableMachine, DurablePhase, LaunchIntent, TerminalBasis},
    managed_receipt::{ManagedLaunch, ManagedReceipt, managed_receipt, operation_failure},
};

use super::mode::TerminationMode;

#[allow(
    clippy::too_many_arguments,
    reason = "receipt assembly keeps every evidence dimension explicit at the schema boundary"
)]
pub(super) fn termination_receipt(
    operation_id: &crate::OperationId,
    instance_id: &crate::InstanceId,
    active: &ActiveMachine,
    fingerprint: crate::RequestFingerprint,
    mode: TerminationMode,
    milestones: Vec<Milestone>,
    terminal: TerminalStatus,
    cleanup: CleanupEvidence,
) -> crate::ExecutionReceipt {
    managed_receipt(ManagedReceipt {
        operation: mode.operation(),
        operation_id: operation_id.clone(),
        instance_id: instance_id.clone(),
        machine_name: active.machine_name().cloned(),
        fingerprint,
        workload: WorkloadEvidence::Resolved {
            identity: active
                .workload()
                .expect("validated active state has resolved workload")
                .clone(),
        },
        backend: active.backend(),
        launch: ManagedLaunch::Stored(Box::new(active.launch_receipt.clone())),
        shape: active.shape().clone(),
        milestones,
        terminal,
        output: Observation::Unavailable(ObservationUnavailable::NotReached),
        cleanup,
        measurement: mode.measurement(),
    })
}

pub(super) fn durable_with_terminal(
    instance_id: &crate::InstanceId,
    active: ActiveMachine,
    operation: OperationKind,
    operation_id: crate::OperationId,
    request_fingerprint: crate::RequestFingerprint,
    receipt: crate::ExecutionReceipt,
) -> DurableMachine {
    let mut machine = DurableMachine::active(instance_id.clone(), active.launch_receipt.clone());
    machine.phase = DurablePhase::Terminal {
        basis: Box::new(TerminalBasis::Active {
            active: Box::new(active),
        }),
        operation,
        operation_id,
        request_fingerprint,
        receipt: Box::new(receipt),
    };
    machine
}

impl<B, S: StateStore> Engine<B, S> {
    /// Writes the record of an Instance that has ended.
    ///
    /// A capture is lost with its record, so for one that was `captured` the write is tried
    /// again. Any other end is only recorded late: the next stop or destroy finds the record
    /// as it was and finishes it.
    ///
    /// # Errors
    ///
    /// Returns the store's failure with `receipt`, which says what has ended all the same.
    pub(super) fn record_end(
        &mut self,
        revision: crate::StateRevision,
        machine: &DurableMachine,
        receipt: &crate::ExecutionReceipt,
        captured: bool,
    ) -> Result<(), ManagedFailure> {
        let written = if captured {
            self.persist_machine(revision, machine)
        } else {
            self.replace_machine(revision, machine)
        };
        written.map(|_| ()).map_err(|failure| {
            let kind = match failure {
                ManagedFailure::StateStore(kind) => kind,
                _ => crate::StateStoreFailureKind::Corrupt,
            };
            ManagedFailure::operation(operation_failure(
                RunFailureKind::StateStore { kind },
                receipt.clone(),
                None,
            ))
        })
    }
}

/// Refuses the record of a machine that another kind of backend launched.
pub(super) fn ensure_backend(
    active: &ActiveMachine,
    backend: crate::BackendKind,
) -> Result<(), ManagedFailure> {
    if active.backend() == backend {
        Ok(())
    } else {
        Err(ManagedFailure::StateStore(
            crate::StateStoreFailureKind::Corrupt,
        ))
    }
}

/// The record of a launch that was rolled back, for an Instance that is kept: the launch's own
/// failure, which a new create may replace and which is released once nothing keeps it. It does not
/// say that no guest ran.
pub(super) fn failed_launch(
    instance_id: &crate::InstanceId,
    intent: &LaunchIntent,
    milestones: &[Milestone],
    evidence: &CleanupEvidence,
) -> DurableMachine {
    // Its intent was recorded, so its workload had been resolved; when is not kept.
    let mut milestones = milestones.to_vec();
    milestones.insert(1, Milestone::new(MilestoneKind::WorkloadResolved, 0));
    let receipt = managed_receipt(ManagedReceipt {
        operation: OperationKind::Launch,
        operation_id: intent.operation_id.clone(),
        instance_id: instance_id.clone(),
        machine_name: intent.machine_name.clone(),
        fingerprint: intent.request_fingerprint.clone(),
        workload: WorkloadEvidence::Resolved {
            identity: intent.workload.clone(),
        },
        backend: intent.backend,
        launch: ManagedLaunch::NotReached,
        shape: intent.requested_shape.clone(),
        milestones,
        terminal: TerminalStatus::Failed,
        output: Observation::Unavailable(ObservationUnavailable::NotReached),
        cleanup: evidence.clone(),
        measurement: MeasurementClass::FacadeManagedLaunch,
    });
    let mut failed = DurableMachine::launching(instance_id.clone(), intent.clone());
    failed.phase = DurablePhase::Terminal {
        basis: Box::new(TerminalBasis::Launch {
            intent: Box::new(intent.clone()),
            relaunched: true,
        }),
        operation: OperationKind::Launch,
        operation_id: intent.operation_id.clone(),
        request_fingerprint: intent.request_fingerprint.clone(),
        receipt: Box::new(receipt),
    };
    failed
}
