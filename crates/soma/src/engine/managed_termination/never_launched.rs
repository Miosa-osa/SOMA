//! The destroy of an Instance whose launch never finished (SOMA#220).
//!
//! A launch left launching when its host restarted under it, and a launch that failed, answered
//! every destroy with 409 for good, so the caller could never let go of the identity. A launch
//! left launching is rolled back exactly as a retry of that launch would roll it back; one that
//! failed already released the host. Either way the record becomes a destroy, so the same request
//! replays and a new create may take the identity.
//!
//! A stop ends no launch, with one exception: a start over a stopped record that a termination
//! claimed while it was in flight, which can never publish.

use crate::{
    Backend, CleanupEvidence, CleanupReason, Milestone, MilestoneKind, Observation,
    ObservationUnavailable, OperationKind, StateStore, TerminalStatus, WorkloadEvidence,
};

use crate::engine::{
    Engine, ManagedFailure, ManagedStateError, RunFailureKind,
    machine_state::{DurableMachine, DurablePhase, LaunchIntent, TerminalBasis},
    managed_receipt::{ManagedLaunch, ManagedReceipt, managed_receipt, operation_failure},
};

use super::{
    admission::TerminationAdmission, mode::TerminationMode, receipt::store_operation_failure,
};

impl<B: Backend, S: StateStore> Engine<B, S> {
    pub(super) fn destroy_never_launched(
        &mut self,
        operation_id: crate::OperationId,
        instance_id: &crate::InstanceId,
        revision: crate::StateRevision,
        intent: LaunchIntent,
        cleaned: bool,
    ) -> Result<crate::ExecutionReceipt, ManagedFailure> {
        // The rollback of a record left launching asks the backend to release what the launch
        // built, so only the backend the launch was sent to may answer it. Another backend owns
        // nothing of the Instance and says so, which read as a finished rollback and recorded a
        // machine that still ran as destroyed. A launch that failed already released its host
        // and nothing is asked of any backend for it; that record is refused to another backend
        // all the same, as a deliberate fail-closed choice: an engine never ends a record of a
        // backend it is not. Either record is left as it was for the backend it names.
        if intent.backend != self.backend.kind() {
            return Err(ManagedFailure::StateStore(
                crate::StateStoreFailureKind::Corrupt,
            ));
        }
        let mode = TerminationMode::Forced;
        let mut milestones = vec![Milestone::new(MilestoneKind::Accepted, 0)];
        let (complete, evidence, failure_kind) = if cleaned {
            milestones.push(Milestone::new(MilestoneKind::CleanupStarted, 0));
            milestones.push(Milestone::new(MilestoneKind::CleanupFinished, 0));
            (true, CleanupEvidence::not_owned(), None)
        } else {
            let cleanup = self.perform_cleanup(
                &operation_id,
                instance_id,
                CleanupReason::ForcedDestroy,
                &mut milestones,
            );
            (cleanup.complete, cleanup.evidence, cleanup.failure_kind)
        };
        let fingerprint = mode.fingerprint(&intent.workload, instance_id);
        let receipt = managed_receipt(ManagedReceipt {
            operation: OperationKind::Destroy,
            operation_id: operation_id.clone(),
            instance_id: instance_id.clone(),
            machine_name: intent.machine_name.clone(),
            fingerprint: fingerprint.clone(),
            workload: WorkloadEvidence::Resolved {
                identity: intent.workload.clone(),
            },
            backend: intent.backend,
            launch: ManagedLaunch::NotReached,
            shape: intent.requested_shape.clone(),
            milestones,
            terminal: if complete {
                mode.terminal_status()
            } else {
                TerminalStatus::Failed
            },
            output: Observation::Unavailable(ObservationUnavailable::NotReached),
            cleanup: evidence,
            measurement: mode.measurement(),
        });
        if !complete {
            // The half-built machine is still owned, so the record stays launching and a later
            // destroy retries the rollback.
            return Err(ManagedFailure::operation(operation_failure(
                failure_kind.unwrap_or(RunFailureKind::CleanupIncomplete),
                receipt,
                None,
            )));
        }
        let mut terminal = DurableMachine::launching(instance_id.clone(), intent.clone());
        terminal.phase = DurablePhase::Terminal {
            // A destroy never says the launch did not run, with the mark or without it.
            basis: Box::new(TerminalBasis::Launch {
                intent: Box::new(intent),
                relaunched: false,
            }),
            operation: OperationKind::Destroy,
            operation_id,
            request_fingerprint: fingerprint,
            receipt: Box::new(receipt.clone()),
        };
        if let Err(failure) = self.replace_machine(revision, &terminal) {
            return Err(store_operation_failure(&failure, receipt));
        }
        Ok(receipt)
    }

    /// Admits a termination that holds the turn over a record left launching.
    ///
    /// A destroy rolls the launch back and records itself. A stop does so only for a launch
    /// over a stopped record that a termination had claimed: that launch can never publish,
    /// and whoever ran it is gone. Any other request waits for the same launch to be sent
    /// again, or for a destroy.
    pub(super) fn admit_unfinished_launch(
        &mut self,
        instance_id: &crate::InstanceId,
        mode: TerminationMode,
        revision: crate::StateRevision,
        launching: DurablePhase,
    ) -> Result<TerminationAdmission, ManagedFailure> {
        let unfinished = ManagedFailure::State(ManagedStateError::RecoveryRequired);
        let (intent, stopped) = match (mode, launching) {
            (TerminationMode::Forced, DurablePhase::Launching { intent, .. }) => {
                return Ok(TerminationAdmission::NeverLaunched {
                    revision,
                    intent,
                    cleaned: false,
                });
            }
            (
                TerminationMode::Graceful,
                DurablePhase::Launching {
                    intent,
                    prior_stop: Some(stopped),
                    ending: true,
                },
            ) => (intent, stopped),
            _ => return Err(unfinished),
        };
        if intent.backend != self.backend.kind() {
            return Err(ManagedFailure::StateStore(
                crate::StateStoreFailureKind::Corrupt,
            ));
        }
        let cleanup = self.perform_cleanup(
            &intent.operation_id,
            instance_id,
            CleanupReason::Rollback,
            &mut vec![Milestone::new(MilestoneKind::Accepted, 0)],
        );
        if !cleanup.complete {
            return Err(unfinished);
        }
        // The record stays as it is. Only the launch that staged a checkpoint restore can
        // reconcile its storage, under the lease a stop does not hold, so the same start sent
        // again puts the stopped record back. The machine it was launched over was stopped and
        // nothing of the launch runs, which is what the earlier stop answers.
        match stopped.phase {
            DurablePhase::Terminal {
                operation: OperationKind::Stop,
                receipt,
                ..
            } => Ok(TerminationAdmission::Replay(*receipt)),
            _ => Err(ManagedFailure::State(ManagedStateError::MachineStopped)),
        }
    }
}
