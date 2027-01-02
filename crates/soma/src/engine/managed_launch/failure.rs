use crate::{
    Backend, BackendFailure, BackendFailureKind, CleanupReason, Milestone, OperationKind,
    StateStore, TerminalStatus,
};

use crate::engine::{
    Engine, FailurePhase, LaunchMachineRequest, ManagedFailure, ManagedStateError, RunFailureKind,
    machine_state::{DurableMachine, DurablePhase, LaunchIntent, TerminalBasis},
    managed_receipt::{ManagedLaunch, operation_failure},
    managed_state::{is_store_conflict, store_failure},
    run_evidence::append_failure,
};

use super::{
    admitted::Admitted,
    receipt::{launch_receipt, store_operation_failure},
};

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

/// Whether a launch failed only because the store would not put its machine on record.
const fn unrecorded(kind: RunFailureKind) -> bool {
    matches!(kind, RunFailureKind::StateStore { .. })
}

impl<B: Backend, S: StateStore> Engine<B, S> {
    /// Takes `active` off record again after a write of it that failed, which may have landed all
    /// the same: a fresh launch goes back to launching, and any other ends at the record's revision.
    pub(super) fn unpublish(
        &mut self,
        active: &DurableMachine,
        intent: &LaunchIntent,
        admitted: &mut Admitted,
    ) {
        let instance_id = &active.instance_id;
        let Ok(Some(stored)) = self.load_machine(instance_id) else {
            return;
        };
        if stored.machine != *active {
            return;
        }
        admitted.revision = stored.revision;
        if admitted.prior_stop.is_none() {
            let launching = DurableMachine::launching(instance_id.clone(), intent.clone());
            if let Ok(revision) = self.replace_machine(stored.revision, &launching) {
                admitted.revision = revision;
            }
        }
    }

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

    /// The refusal of a restore whose checkpoint cannot be opened, or `None` when it can.
    ///
    /// It is the failure the launch itself would answer. Asked before the stopped record is
    /// replaced, it leaves nothing to reconcile for a restore that names a checkpoint that is not
    /// there: nothing was staged, and no store has to be there to say so.
    pub(super) fn unusable_checkpoint(
        &self,
        request: &LaunchMachineRequest,
        intent: &LaunchIntent,
        checkpoint: &crate::OperationId,
        resolved_at: u64,
        milestones: &[Milestone],
    ) -> Option<ManagedFailure> {
        let kind = self
            .backend
            .check_checkpoint(
                &request.instance_id,
                checkpoint,
                intent.workload.generation_id(),
            )
            .err()?
            .kind();
        let mut milestones = milestones.to_vec();
        append_failure(&mut milestones, BackendFailure::new(kind, resolved_at));
        let receipt = launch_receipt(
            request,
            intent.request_fingerprint.clone(),
            crate::WorkloadEvidence::Resolved {
                identity: intent.workload.clone(),
            },
            self.backend.kind(),
            ManagedLaunch::NotReached,
            milestones,
            crate::CleanupEvidence::not_owned(),
            TerminalStatus::Failed,
        );
        let kind = RunFailureKind::Backend {
            phase: FailurePhase::Launch,
            kind,
        };
        Some(ManagedFailure::operation(operation_failure(
            kind, receipt, None,
        )))
    }

    /// Rolls a failed launch back and records its end.
    ///
    /// `admitted.relaunched` says the launch, or an attempt of it this one was admitted over, may
    /// have run a guest, so the record it leaves must not settle it as one that never ran.
    #[allow(
        clippy::too_many_arguments,
        reason = "failed launch preserves its complete transaction context"
    )]
    pub(super) fn fail_launch(
        &mut self,
        request: &LaunchMachineRequest,
        intent: &LaunchIntent,
        admitted: Admitted,
        checkpoint: Option<&crate::OperationId>,
        fingerprint: crate::RequestFingerprint,
        workload: crate::WorkloadIdentity,
        mut milestones: Vec<Milestone>,
        kind: RunFailureKind,
    ) -> ManagedFailure {
        let Admitted {
            revision,
            prior_stop,
            replaced,
            relaunched,
        } = admitted;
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
        // Nothing was built and nothing is left, so none is kept for the refusal: the record this
        // launch replaced goes back, or `None` releases the launch's own, and the same operation
        // is admitted again, with the requirement or without it (ADR 0102). A launch admitted over an earlier attempt of itself keeps its record
        // launching instead: released, the record would read as a launch that never began, and
        // the attempt this one rolled back may have run. The same operation is still admitted
        // again, and it or a destroy moves the record on (ADR 0105). Once a termination marked
        // it nothing is admitted over it, so there it ends as any other failed launch does.
        //
        // A fresh launch whose machine the store would not record keeps its record launching too:
        // its caller is told that it may send the same launch again, and an end would refuse it.
        let unbuilt = cleanup.complete && prior_stop.is_none() && built_nothing(kind);
        let unrecorded = prior_stop.is_none() && unrecorded(kind);
        let end = if unbuilt && !relaunched {
            Some(replaced.map(|record| *record))
        } else if (unbuilt || unrecorded)
            && self
                .claimed_revision(&request.instance_id, intent)
                .is_none()
        {
            None
        } else if cleanup.complete && self.reconcile_checkpoint_launch(intent, request, checkpoint)
        {
            Some(Some(prior_stop.map_or_else(
                || {
                    let mut terminal =
                        DurableMachine::launching(request.instance_id.clone(), intent.clone());
                    terminal.phase = DurablePhase::Terminal {
                        basis: Box::new(TerminalBasis::Launch {
                            intent: Box::new(intent.clone()),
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
            )))
        } else {
            // What was built is still owned, or its storage is not reconciled: the record stays
            // launching for the same launch or a destroy to finish.
            None
        };
        if let Some(end) = end {
            let mut written = self.end_launch(&request.instance_id, revision, end.as_ref());
            // A termination that stopped waiting for this launch marked the record under it.
            // The launch still holds the turn, so it ends its own record at the mark's revision.
            if written.as_ref().is_err_and(is_store_conflict)
                && let Some(marked) = self.claimed_revision(&request.instance_id, intent)
            {
                written = self.end_launch(&request.instance_id, marked, end.as_ref());
            }
            if let Err(failure) = written {
                return store_operation_failure(&failure, receipt);
            }
        }
        ManagedFailure::operation(operation_failure(kind, receipt, None))
    }

    /// Writes the end of a failed launch over its record: the record that replaces it, or its
    /// release when there is none.
    fn end_launch(
        &mut self,
        instance_id: &crate::InstanceId,
        revision: crate::StateRevision,
        end: Option<&DurableMachine>,
    ) -> Result<(), ManagedFailure> {
        match end {
            Some(record) => self.replace_machine(revision, record).map(|_| ()),
            None => self
                .state
                .release(instance_id, revision)
                .map_err(store_failure),
        }
    }

    /// The revision of the record of this launch once a termination has marked it as ending,
    /// or `None` when the record is anything else.
    fn claimed_revision(
        &mut self,
        instance_id: &crate::InstanceId,
        intent: &LaunchIntent,
    ) -> Option<crate::StateRevision> {
        let stored = self.load_machine(instance_id).ok()??;
        match &stored.machine.phase {
            DurablePhase::Launching {
                intent: existing,
                ending: true,
                ..
            } if existing.as_ref() == intent => Some(stored.revision),
            _ => None,
        }
    }

    /// Releases what a machine whose host is gone left behind, before a launch reuses its
    /// identity. Only the backend's own liveness answer leads here, so a machine it reports live
    /// keeps its record, and a cleanup that cannot finish keeps it too.
    ///
    /// The cleanup is timed on the clock of the launch it ends, which this process may start only
    /// now. Its times therefore have their own timeline and are not placed on that of the launch
    /// that takes the identity over.
    pub(super) fn release_lost_machine(
        &mut self,
        launch: &crate::OperationId,
        instance_id: &crate::InstanceId,
    ) -> Result<(), ManagedFailure> {
        let cleanup = self.perform_cleanup(
            launch,
            instance_id,
            CleanupReason::ForcedDestroy,
            &mut Vec::new(),
        );
        if cleanup.complete {
            Ok(())
        } else {
            Err(ManagedFailure::State(
                ManagedStateError::MachineAlreadyExists,
            ))
        }
    }
}
