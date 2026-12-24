use crate::{
    Backend, BackendFailureKind, CleanupReason, Milestone, OperationKind, StateStore,
    TerminalStatus,
};

use crate::engine::{
    Engine, FailurePhase, LaunchMachineRequest, ManagedFailure, RunFailureKind,
    machine_state::{DurableMachine, DurablePhase, LaunchIntent, TerminalBasis},
    managed_receipt::{ManagedLaunch, operation_failure},
    managed_state::store_failure,
};

use super::receipt::{launch_receipt, store_operation_failure};

/// Whether a launch was refused for want of a prepared machine, before a machine was built.
const fn built_nothing(kind: RunFailureKind) -> bool {
    matches!(
        kind,
        RunFailureKind::Backend {
            phase: FailurePhase::Launch,
            kind: BackendFailureKind::PreparedPoolShort | BackendFailureKind::PreparedNotOffered,
        }
    )
}

impl<B: Backend, S: StateStore> Engine<B, S> {
    pub(super) fn reconcile_checkpoint_launch(
        &mut self,
        intent: &LaunchIntent,
        request: &LaunchMachineRequest,
        checkpoint: Option<&crate::OperationId>,
    ) -> bool {
        checkpoint.is_none_or(|checkpoint| {
            self.backend
                .reconcile_checkpoint_launch(
                    &request.instance_id,
                    &intent.operation_id,
                    checkpoint,
                    intent.workload.generation_id(),
                )
                .is_ok()
        })
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "failed launch preserves its complete transaction context"
    )]
    pub(super) fn fail_launch(
        &mut self,
        request: &LaunchMachineRequest,
        intent: LaunchIntent,
        revision: crate::StateRevision,
        prior_stop: Option<Box<DurableMachine>>,
        checkpoint: Option<&crate::OperationId>,
        fingerprint: crate::RequestFingerprint,
        workload: crate::WorkloadIdentity,
        mut milestones: Vec<Milestone>,
        kind: RunFailureKind,
        relaunched: bool,
    ) -> ManagedFailure {
        let cleanup = self.perform_cleanup(
            &request.operation_id,
            &request.instance_id,
            CleanupReason::Rollback,
            &mut milestones,
        );
        let kind = cleanup.kind_or(kind);
        let receipt = launch_receipt(
            request,
            fingerprint.clone(),
            crate::WorkloadEvidence::Resolved { identity: workload },
            self.backend.kind(),
            ManagedLaunch::NotReached,
            milestones,
            cleanup.evidence,
            TerminalStatus::Failed,
        );
        if cleanup.complete && prior_stop.is_none() && built_nothing(kind) {
            // Nothing was built and nothing is left, so no record is kept for the refusal: the
            // same operation is admitted again, with the requirement or without it (ADR 0102).
            // A launch admitted over an earlier attempt of itself keeps its record launching
            // instead: released, the record would read as a launch that never began, and the
            // attempt this one rolled back may have run. The same operation is still admitted
            // again, and it or a destroy moves the record on (ADR 0105).
            if !relaunched && let Err(failure) = self.state.release(&request.instance_id, revision)
            {
                return store_operation_failure(&store_failure(failure), receipt);
            }
        } else if cleanup.complete && self.reconcile_checkpoint_launch(&intent, request, checkpoint)
        {
            let terminal = prior_stop.map_or_else(
                || {
                    let mut terminal =
                        DurableMachine::launching(request.instance_id.clone(), intent.clone());
                    terminal.phase = DurablePhase::Terminal {
                        basis: Box::new(TerminalBasis::Launch {
                            intent: Box::new(intent),
                            relaunched,
                        }),
                        operation: OperationKind::Launch,
                        operation_id: request.operation_id.clone(),
                        request_fingerprint: fingerprint,
                        receipt: Box::new(receipt.clone()),
                    };
                    terminal
                },
                |stopped| *stopped,
            );
            if let Err(failure) = self.replace_machine(revision, &terminal) {
                return store_operation_failure(&failure, receipt);
            }
        }
        ManagedFailure::operation(operation_failure(kind, receipt, None))
    }
}
