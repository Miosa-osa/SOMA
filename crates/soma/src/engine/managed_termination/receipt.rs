use crate::{
    CleanupEvidence, Milestone, Observation, ObservationUnavailable, OperationKind, StateStore,
    TerminalStatus, WorkloadEvidence,
};

use crate::engine::{
    Engine, ManagedFailure, RunFailureKind,
    machine_state::{ActiveMachine, DurableMachine, DurablePhase, TerminalBasis},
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
