use crate::{
    Backend, CapturedOutput, CleanupEvidence, CleanupReason, CommandStatus, Milestone, Observation,
    ObservationUnavailable, OperationKind, StateStore, TerminalStatus,
};

use super::{
    admission::ExecutionAdmission,
    disposition::CommandDisposition,
    durable_with_phase,
    receipt::{execution_receipt, store_operation_failure},
};
use crate::engine::{
    Engine, ExecuteMachineRequest, ManagedFailure, RunFailureKind,
    machine_state::{ActiveMachine, DurablePhase, ExecutionTombstone, TerminalBasis},
    managed_receipt::operation_failure,
};

impl<B: Backend, S: StateStore> Engine<B, S> {
    /// Records one failed execution and settles what happens to the machine that ran it.
    ///
    /// A disposition that keeps the machine leaves it owned and ready: no cleanup is asked for,
    /// no terminal phase is written, and the durable state goes back to the active phase the
    /// admission found. The failure still carries its receipt, so a caller reads what happened
    /// and the sandbox it was aimed at is still there to be asked again.
    #[allow(
        clippy::too_many_arguments,
        reason = "failed execution retains transaction and output evidence"
    )]
    pub(super) fn fail_execution(
        &mut self,
        request: &ExecuteMachineRequest,
        admission: ExecutionAdmission,
        mut milestones: Vec<Milestone>,
        kind: RunFailureKind,
        observed: Option<(CapturedOutput, crate::OutputMetadata, CommandStatus)>,
        disposition: CommandDisposition,
    ) -> ManagedFailure {
        // Only a machine nobody observed is released. The rest were never in doubt, and asking
        // for their cleanup is the whole of the defect this disposition exists to prevent.
        let cleanup = (!disposition.keeps_the_machine()).then(|| {
            self.perform_cleanup(
                &request.operation_id,
                &request.instance_id,
                CleanupReason::UncertainCommandTermination,
                &mut milestones,
            )
        });
        let (output, output_evidence, terminal) = observed.map_or_else(
            || {
                (
                    None,
                    Observation::Unavailable(ObservationUnavailable::NotReached),
                    TerminalStatus::Failed,
                )
            },
            |(output, metadata, status)| {
                (
                    Some(output),
                    Observation::Observed(metadata),
                    crate::engine::run_evidence::terminal_status(status),
                )
            },
        );
        // A machine that is kept performed no cleanup, and its receipt says so rather than
        // claiming resources it still owns were released.
        let (kind, evidence, released) = match cleanup {
            Some(cleanup) => (cleanup.kind_or(kind), cleanup.evidence, cleanup.complete),
            None => (kind, CleanupEvidence::not_owned(), false),
        };
        let receipt = execution_receipt(
            &request.operation_id,
            &request.instance_id,
            &admission.active,
            admission.fingerprint.clone(),
            milestones,
            terminal,
            output_evidence,
            evidence,
        );
        if let Err(failure) =
            self.settle_machine(request, admission, &receipt, released, disposition)
        {
            return store_operation_failure(&failure, receipt, output);
        }
        ManagedFailure::operation(operation_failure(kind, receipt, output))
    }

    /// Moves the machine's durable phase to wherever this failure leaves it.
    ///
    /// A released machine gets its terminal phase, with the receipt as the durable record of why.
    /// A kept one goes back to active, which is where it was before the operation was admitted.
    /// A command that ran until the guest stopped it is remembered there, so a caller that sends
    /// the operation again is refused a replay and the command never runs twice.
    fn settle_machine(
        &mut self,
        request: &ExecuteMachineRequest,
        admission: ExecutionAdmission,
        receipt: &crate::ExecutionReceipt,
        released: bool,
        disposition: CommandDisposition,
    ) -> Result<(), ManagedFailure> {
        let phase = if released {
            DurablePhase::Terminal {
                basis: Box::new(TerminalBasis::Active {
                    active: Box::new(admission.active),
                }),
                operation: OperationKind::Execute,
                operation_id: request.operation_id.clone(),
                request_fingerprint: admission.fingerprint,
                receipt: Box::new(receipt.clone()),
            }
        } else {
            let mut active = admission.active;
            if disposition == CommandDisposition::StoppedByTheGuest {
                let tombstone = ExecutionTombstone::without_a_result(receipt)
                    .map_err(|failure| ManagedFailure::StateStore(failure.kind()))?;
                active.record_completed(tombstone);
            }
            DurablePhase::Active {
                active: Box::new(active),
            }
        };
        let next = durable_with_phase(&request.instance_id, phase);
        self.persist_machine(admission.revision, &next).map(|_| ())
    }

    /// Releases the machine of a command nobody is running any more, and records how it ended.
    pub(in crate::engine) fn recover_interrupted_execution(
        &mut self,
        revision: crate::StateRevision,
        instance_id: &crate::InstanceId,
        active: ActiveMachine,
        operation_id: crate::OperationId,
        request_fingerprint: crate::RequestFingerprint,
    ) -> ManagedFailure {
        // The record names the backend that holds the machine. Another one would be asked to
        // release a machine it never had, and its answer would end the record all the same.
        if active.backend() != self.backend.kind() {
            return ManagedFailure::StateStore(crate::StateStoreFailureKind::Corrupt);
        }
        let mut milestones = vec![crate::Milestone::new(crate::MilestoneKind::Accepted, 0)];
        let cleanup = self.perform_cleanup(
            &operation_id,
            instance_id,
            CleanupReason::UncertainCommandTermination,
            &mut milestones,
        );
        let kind = cleanup.kind_or(RunFailureKind::Interrupted);
        let receipt = execution_receipt(
            &operation_id,
            instance_id,
            &active,
            request_fingerprint.clone(),
            milestones,
            TerminalStatus::Failed,
            Observation::Unavailable(ObservationUnavailable::NotReached),
            cleanup.evidence,
        );
        if cleanup.complete {
            let terminal = durable_with_phase(
                instance_id,
                DurablePhase::Terminal {
                    basis: Box::new(TerminalBasis::Active {
                        active: Box::new(active),
                    }),
                    operation: OperationKind::Execute,
                    operation_id,
                    request_fingerprint,
                    receipt: Box::new(receipt.clone()),
                },
            );
            if let Err(failure) = self.replace_machine(revision, &terminal) {
                return store_operation_failure(&failure, receipt, None);
            }
        }
        ManagedFailure::operation(operation_failure(kind, receipt, None))
    }
}
