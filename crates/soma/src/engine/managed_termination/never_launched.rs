//! The destroy of an Instance whose launch never finished (SOMA#220).
//!
//! A launch left launching when its host restarted under it, and a launch that failed, answered
//! every destroy with 409 for good, so the caller could never let go of the identity. A launch
//! left launching is rolled back exactly as a retry of that launch would roll it back; one that
//! failed already released the host. Either way the record becomes a destroy, so the same request
//! replays and a new create may take the identity.
//!
//! A stop ends no launch, with one exception: a start over a stopped record, or over an imported
//! recovery, that a termination claimed while it was in flight, which can never publish.

use crate::{
    Backend, CleanupEvidence, CleanupReason, Milestone, MilestoneKind, Observation,
    ObservationUnavailable, OperationKind, StateStore, TerminalStatus, WorkloadEvidence,
};

use crate::engine::{
    Engine, FailurePhase, ManagedFailure, ManagedStateError, RunFailureKind,
    machine_state::{DurableMachine, DurablePhase, LaunchIntent, TerminalBasis},
    managed_receipt::{ManagedLaunch, ManagedReceipt, managed_receipt, operation_failure},
};

use super::{
    admission::{NeverLaunched, TerminationAdmission},
    kept::Keeps,
    mode::TerminationMode,
    receipt::failed_launch,
};

impl<B: Backend, S: StateStore> Engine<B, S> {
    /// Rolls the launch back if it was left launching, and records the destroy.
    ///
    /// The Instance is kept when `keeps` says so: its record is what names what an earlier
    /// machine, or this launch's own, published. The machine host of the launch may have been
    /// alive and published a capture until the rollback, so it is asked after it.
    pub(super) fn destroy_never_launched(
        &mut self,
        operation_id: crate::OperationId,
        instance_id: &crate::InstanceId,
        launch: NeverLaunched,
        keeps: &mut Keeps<'_>,
    ) -> Result<crate::ExecutionReceipt, ManagedFailure> {
        let NeverLaunched {
            revision,
            intent,
            cleaned,
            prior,
        } = launch;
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
        if complete && keeps()? {
            let kept = if let Some(prior) = &prior {
                // Marked, so the same start sent again puts the earlier record back and launches
                // nothing under this answer. This caller holds the turn, so nothing else runs it.
                let mut marked = DurableMachine::restoring(
                    instance_id.clone(),
                    (*intent).clone(),
                    (**prior).clone(),
                );
                if let DurablePhase::Launching { ending, .. } = &mut marked.phase {
                    *ending = true;
                }
                marked
            } else {
                failed_launch(instance_id, &intent, &milestones, &evidence)
            };
            self.replace_machine(revision, &kept)?;
            return Ok(kept_receipt(
                &operation_id,
                instance_id,
                &intent,
                prior.map(|prior| prior.phase),
                milestones,
                evidence,
            ));
        }
        let mut owed = None;
        if complete && prior.is_some() {
            // After this no record names the start, and its repeat, which would have reconciled
            // what it staged, is refused. So the record is what a reversal that was not answered
            // is asked again from, and the destroy is refused until it is. One the store will not
            // do does not keep the sandbox (ADR 0063).
            let settled = self
                .backend
                .settle_checkpoint_launch(instance_id, &intent.operation_id);
            if let Err(failure) = settled
                && failure.kind() == crate::BackendFailureKind::VolumeBusy
            {
                owed = Some(RunFailureKind::Backend {
                    phase: FailurePhase::Cleanup,
                    kind: failure.kind(),
                });
            }
        }
        let ended = complete && owed.is_none();
        let terminal = if ended {
            TerminalStatus::Destroyed
        } else {
            TerminalStatus::Failed
        };
        let receipt = never_launched_receipt(
            TerminationMode::Forced,
            &operation_id,
            instance_id,
            &intent,
            milestones,
            terminal,
            evidence,
        );
        if !ended {
            // The half-built machine is still owned, or its volume still holds what the start
            // left, so the record stays launching and a later destroy retries both.
            return Err(ManagedFailure::operation(operation_failure(
                failure_kind
                    .or(owed)
                    .unwrap_or(RunFailureKind::CleanupIncomplete),
                receipt,
                None,
            )));
        }
        let mut terminal = DurableMachine::launching(instance_id.clone(), (*intent).clone());
        terminal.phase = DurablePhase::Terminal {
            // A destroy never says the launch did not run, with the mark or without it.
            basis: Box::new(TerminalBasis::Launch {
                intent,
                relaunched: false,
            }),
            operation: OperationKind::Destroy,
            operation_id,
            request_fingerprint: receipt.request_fingerprint().clone(),
            receipt: Box::new(receipt.clone()),
        };
        self.record_end(revision, &terminal, &receipt, false)?;
        Ok(receipt)
    }

    /// Admits a termination that holds the turn over a record left launching.
    ///
    /// A destroy rolls the launch back and records itself. A stop rolls back only a launch over
    /// a stopped record, or an imported recovery, that a termination had claimed: that launch
    /// can never publish, and whoever ran it is gone. Any other request waits for the same
    /// launch to be sent again, or for a destroy.
    pub(super) fn admit_unfinished_launch(
        &mut self,
        operation_id: &crate::OperationId,
        instance_id: &crate::InstanceId,
        mode: TerminationMode,
        revision: crate::StateRevision,
        launching: DurablePhase,
    ) -> Result<TerminationAdmission, ManagedFailure> {
        let unfinished = ManagedFailure::State(ManagedStateError::RecoveryRequired);
        let (intent, prior) = match (mode, launching) {
            (
                TerminationMode::Forced,
                DurablePhase::Launching {
                    intent, prior_stop, ..
                },
            ) => {
                return Ok(TerminationAdmission::NeverLaunched(NeverLaunched {
                    revision,
                    intent,
                    cleaned: false,
                    prior: prior_stop,
                }));
            }
            (
                TerminationMode::Graceful,
                DurablePhase::Launching {
                    intent,
                    prior_stop: Some(prior),
                    ending: true,
                },
            ) => (intent, prior),
            _ => return Err(unfinished),
        };
        if intent.backend != self.backend.kind() {
            return Err(ManagedFailure::StateStore(
                crate::StateStoreFailureKind::Corrupt,
            ));
        }
        let mut milestones = vec![Milestone::new(MilestoneKind::Accepted, 0)];
        let cleanup = self.perform_cleanup(
            &intent.operation_id,
            instance_id,
            CleanupReason::Rollback,
            &mut milestones,
        );
        if !cleanup.complete {
            return Err(unfinished);
        }
        Ok(TerminationAdmission::Replay(kept_receipt(
            operation_id,
            instance_id,
            &intent,
            Some(prior.phase),
            milestones,
            cleanup.evidence,
        )))
    }
}

/// What a termination answers over a rolled back launch that leaves its Instance kept.
///
/// The record of a launch over an earlier one stays launching. Only the launch that staged a
/// checkpoint restore can reconcile its storage, under the lease a termination does not hold, so
/// the same start sent again puts the earlier record back. A machine that was stopped before the
/// launch is what the earlier stop answers. An imported recovery, and a launch over nothing it
/// could restore, had no machine and no receipt, so their answer is made here.
fn kept_receipt(
    operation_id: &crate::OperationId,
    instance_id: &crate::InstanceId,
    intent: &LaunchIntent,
    prior: Option<DurablePhase>,
    milestones: Vec<Milestone>,
    evidence: CleanupEvidence,
) -> crate::ExecutionReceipt {
    match prior {
        Some(DurablePhase::Terminal { receipt, .. }) => *receipt,
        _ => never_launched_receipt(
            TerminationMode::Graceful,
            operation_id,
            instance_id,
            intent,
            milestones,
            TerminalStatus::Stopped,
            evidence,
        ),
    }
}

#[allow(
    clippy::too_many_arguments,
    reason = "a receipt states every part of its evidence"
)]
fn never_launched_receipt(
    mode: TerminationMode,
    operation_id: &crate::OperationId,
    instance_id: &crate::InstanceId,
    intent: &LaunchIntent,
    milestones: Vec<Milestone>,
    terminal: TerminalStatus,
    cleanup: CleanupEvidence,
) -> crate::ExecutionReceipt {
    managed_receipt(ManagedReceipt {
        operation: mode.operation(),
        operation_id: operation_id.clone(),
        instance_id: instance_id.clone(),
        machine_name: intent.machine_name.clone(),
        fingerprint: mode.fingerprint(&intent.workload, instance_id),
        workload: WorkloadEvidence::Resolved {
            identity: intent.workload.clone(),
        },
        backend: intent.backend,
        launch: ManagedLaunch::NotReached,
        shape: intent.requested_shape.clone(),
        milestones,
        terminal,
        output: Observation::Unavailable(ObservationUnavailable::NotReached),
        cleanup,
        measurement: mode.measurement(),
    })
}
