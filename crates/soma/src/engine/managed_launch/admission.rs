use crate::{
    Backend, CleanupReason, Milestone, MilestoneKind, OperationKind, SandboxLiveness, StateStore,
};

use crate::engine::{
    Engine, LaunchMachineRequest, ManagedFailure, ManagedStateError,
    machine_state::{DurableMachine, DurablePhase, LaunchIntent, TerminalBasis, VersionedMachine},
    managed::ReplayEvidence,
    managed_state::is_store_conflict,
};

use super::{
    admitted::{Admitted, LaunchAdmission},
    settled::{leaves_launch_unknown, published},
};

impl<B: Backend, S: StateStore> Engine<B, S> {
    pub(super) fn admit_workspace_start(
        &mut self,
        request: &LaunchMachineRequest,
        intent: &LaunchIntent,
        allocations: [&crate::RequestFingerprint; 2],
        resolved_at: u64,
        milestones: &mut Vec<Milestone>,
    ) -> Result<LaunchAdmission, ManagedFailure> {
        let Some(stored) = self.load_machine(&request.instance_id)? else {
            return self.admit_launch(request, intent, resolved_at, milestones);
        };
        match stored.machine.phase {
            DurablePhase::Terminal {
                operation: OperationKind::Stop,
                ..
            } => {
                let Some(active) = stored.machine.stopped_source(intent) else {
                    return Err(ManagedFailure::State(ManagedStateError::OperationConflict));
                };
                // Bound to its volume, or as recorded before a start was; kept alive or not.
                let allocation = active.launch_receipt.request_fingerprint();
                if !allocations
                    .iter()
                    .any(|launch| crate::fingerprint::names_launch(allocation, launch))
                {
                    return Err(ManagedFailure::State(ManagedStateError::OperationConflict));
                }
                self.admit_restore(request, intent, None, resolved_at, milestones)
            }
            DurablePhase::Launching {
                prior_stop: Some(_),
                ..
            } => self.admit_restore(request, intent, None, resolved_at, milestones),
            _ => self.admit_launch(request, intent, resolved_at, milestones),
        }
    }

    pub(super) fn admit_restore(
        &mut self,
        request: &LaunchMachineRequest,
        intent: &LaunchIntent,
        checkpoint: Option<&crate::OperationId>,
        resolved_at: u64,
        milestones: &mut Vec<Milestone>,
    ) -> Result<LaunchAdmission, ManagedFailure> {
        let stored = self
            .load_machine(&request.instance_id)?
            .ok_or(ManagedFailure::State(ManagedStateError::MachineNotFound))?;
        match &stored.machine.phase {
            DurablePhase::Active { active }
                if active.launch_receipt.operation_id() == &request.operation_id
                    && active.launch_receipt.request_fingerprint()
                        == &intent.request_fingerprint =>
            {
                return Ok(LaunchAdmission::Replay(Box::new(
                    active.launch_receipt.clone(),
                )));
            }
            DurablePhase::Launching {
                intent: existing,
                prior_stop: Some(stopped),
                ending,
            } if existing.as_ref() == intent => {
                // Admission runs with the exclusive restore lease. No earlier request or
                // half-started host can still begin a launch on this Instance.
                let cleanup = self.perform_cleanup(
                    &intent.operation_id,
                    &request.instance_id,
                    CleanupReason::Rollback,
                    milestones,
                );
                if !cleanup.complete
                    || !self.reconcile_checkpoint_launch(intent, request, checkpoint)
                {
                    return Err(ManagedFailure::State(ManagedStateError::RecoveryRequired));
                }
                if *ending {
                    // A termination claimed this launch and whoever ran it is gone. Its storage
                    // is reconciled now, so the stopped record goes back and nothing is launched.
                    self.replace_machine(stored.revision, stopped)?;
                    return Err(ManagedFailure::State(ManagedStateError::OperationConflict));
                }
                *milestones = vec![
                    Milestone::new(MilestoneKind::Accepted, 0),
                    Milestone::new(MilestoneKind::WorkloadResolved, resolved_at),
                ];
                return Ok(LaunchAdmission::Proceed(Admitted {
                    prior_stop: Some(stopped.clone()),
                    ..Admitted::fresh(stored.revision, true)
                }));
            }
            _ => {}
        }
        if !stored.machine.permits_checkpoint_restore(intent)
            || (checkpoint.is_none()
                && matches!(stored.machine.phase, DurablePhase::Recovery { .. }))
        {
            return Err(ManagedFailure::State(ManagedStateError::OperationConflict));
        }
        if let Some(refused) = checkpoint.and_then(|checkpoint| {
            self.unusable_checkpoint(request, intent, checkpoint, resolved_at, milestones)
        }) {
            return Err(refused);
        }
        let pending = DurableMachine::restoring(
            request.instance_id.clone(),
            intent.clone(),
            stored.machine.clone(),
        );
        let revision = self
            .replace_machine(stored.revision, &pending)
            .map_err(|failure| {
                if is_store_conflict(&failure) {
                    ManagedFailure::State(ManagedStateError::OperationConflict)
                } else {
                    failure
                }
            })?;
        Ok(LaunchAdmission::Proceed(Admitted {
            prior_stop: Some(Box::new(stored.machine)),
            ..Admitted::fresh(revision, false)
        }))
    }

    pub(super) fn admit_launch(
        &mut self,
        request: &LaunchMachineRequest,
        intent: &LaunchIntent,
        resolved_at: u64,
        milestones: &mut Vec<Milestone>,
    ) -> Result<LaunchAdmission, ManagedFailure> {
        let pending = DurableMachine::launching(request.instance_id.clone(), intent.clone());
        match self.create_machine(&pending) {
            Ok(revision) => {
                return Ok(LaunchAdmission::Proceed(Admitted::fresh(revision, false)));
            }
            Err(failure) if is_store_conflict(&failure) => {}
            Err(failure) => return Err(failure),
        }
        let stored = self
            .load_machine(&request.instance_id)?
            .ok_or(ManagedFailure::StateStore(
                crate::StateStoreFailureKind::Conflict,
            ))?;
        let stored = self.settle_before_launch(&request.instance_id, stored)?;
        // Whatever this launch replaces or rolls back below may be a machine an earlier attempt
        // of the same operation ran, so its own failure must not read as "never ran".
        let relaunched = leaves_launch_unknown(&stored.machine, &request.operation_id);
        // One Suspension runs once. A resume whose own operation already produced a machine is
        // replayed below when it is the request that was recorded, and never launched again
        // otherwise, whether that machine is lost, ended or still there.
        let resumed_before = request.resume.is_some()
            && published(&stored.machine)
                .is_some_and(|ran| ran.launch_receipt.operation_id() == &request.operation_id);
        // Its own failure is not replayed to it either: only this resume, sent again, can settle
        // a Suspension its failure left in doubt, and every other one waits for that (ADR 0105).
        let failed_before = request.resume.is_some() && is_failure_of(&stored.machine, intent);
        match &stored.machine.phase {
            DurablePhase::Launching {
                intent: existing,
                prior_stop: None,
                ending: false,
            } if existing.as_ref() == intent => {
                self.admit_repeat(request, intent, stored.revision, relaunched, milestones)
            }
            DurablePhase::Active { active }
                if active.launch_receipt.operation_id() == &request.operation_id
                    && active.launch_receipt.request_fingerprint()
                        == &intent.request_fingerprint =>
            {
                Ok(LaunchAdmission::Replay(Box::new(
                    active.launch_receipt.clone(),
                )))
            }
            DurablePhase::Terminal {
                basis,
                operation: OperationKind::Launch,
                operation_id,
                request_fingerprint,
                receipt,
            } if !failed_before
                && matches!(
                    basis.as_ref(),
                    TerminalBasis::Launch { intent: existing, .. } if existing.as_ref() == intent
                )
                && operation_id == &request.operation_id
                && request_fingerprint == &intent.request_fingerprint =>
            {
                Err(ManagedFailure::ReplayUnavailable(
                    ReplayEvidence::from_receipt(receipt.as_ref().clone()),
                ))
            }
            // The machine this record names is gone (its worker crashed or was killed), so a
            // create of the same identity releases what is left and boots it again (SOMA#220). This
            // launch holds the Instance turn, so nobody is running the command of a record left
            // executing either.
            DurablePhase::Active { active } | DurablePhase::Executing { active, .. }
                if !resumed_before
                    && active.backend() == self.backend.kind()
                    && self.backend.liveness(&request.instance_id) == SandboxLiveness::Absent =>
            {
                let launch = active.launch_receipt.operation_id().clone();
                self.release_lost_machine(&launch, &request.instance_id, milestones)?;
                *milestones = vec![
                    Milestone::new(MilestoneKind::Accepted, 0),
                    Milestone::new(MilestoneKind::WorkloadResolved, resolved_at),
                ];
                self.replace_pending(stored, &pending, relaunched)
            }
            DurablePhase::Active { .. } => Err(ManagedFailure::State(
                ManagedStateError::MachineAlreadyExists,
            )),
            // A destroyed Instance, or a launch that failed, ended with its cleanup complete: the
            // record holds only the evidence an exact repeat replays, which the arm above still
            // answers, except to a resume. A new operation takes the identity at once rather than
            // after the retention sweep, and the swap is against the revision read, so a record
            // that moved is kept.
            DurablePhase::Terminal { operation_id, .. }
                if !resumed_before
                    && (failed_before || operation_id != &request.operation_id)
                    && self.owes_nothing(&stored.machine)? =>
            {
                self.replace_pending(stored, &pending, relaunched)
            }
            _ => Err(ManagedFailure::State(ManagedStateError::OperationConflict)),
        }
    }

    /// Puts a new launch over a record that may be replaced, against the revision read, so a
    /// record that moved meanwhile is kept.
    fn replace_pending(
        &mut self,
        stored: VersionedMachine,
        pending: &DurableMachine,
        relaunched: bool,
    ) -> Result<LaunchAdmission, ManagedFailure> {
        self.replace_machine(stored.revision, pending)
            .map(|revision| {
                LaunchAdmission::Proceed(Admitted {
                    replaced: Some(Box::new(stored.machine)),
                    ..Admitted::fresh(revision, relaunched)
                })
            })
            .map_err(|failure| {
                if is_store_conflict(&failure) {
                    ManagedFailure::State(ManagedStateError::OperationConflict)
                } else {
                    failure
                }
            })
    }
}

/// Whether `record` is the end the launch `intent` names recorded of its own failure, with
/// everything it held released.
fn is_failure_of(record: &DurableMachine, intent: &LaunchIntent) -> bool {
    matches!(
        &record.phase,
        DurablePhase::Terminal { basis, operation: OperationKind::Launch, receipt, .. }
            if receipt.cleanup().is_complete() && matches!(
                basis.as_ref(),
                TerminalBasis::Launch { intent: existing, .. } if existing.as_ref() == intent
            )
    )
}
