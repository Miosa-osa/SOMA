//! Launch a managed machine: admit it, launch it on the backend, and record its receipt.

use crate::{Observation, PreparationClass};

use super::{
    Backend, CleanupEvidence, DurableMachine, DurablePhase, Engine, FailurePhase, LaunchAdmission,
    LaunchIntent, LaunchMachineRequest, LockedLaunch, MachineLaunch, ManagedFailure, ManagedLaunch,
    ManagedStateError, Milestone, MilestoneKind, RunFailureKind, StateStore, TerminalStatus,
    WorkloadEvidence, append_failure, append_launch, append_milestone, launch_receipt,
    operation_failure, store_operation_failure, validate_launch,
};
use crate::engine::managed_state::is_store_conflict;

impl<B: Backend, S: StateStore> Engine<B, S> {
    #[allow(
        clippy::too_many_lines,
        reason = "fresh launch and restore share the write-ahead transaction"
    )]
    pub(super) fn launch_managed(
        &mut self,
        request: &LaunchMachineRequest,
        locked: Option<LockedLaunch<'_>>,
    ) -> Result<MachineLaunch, ManagedFailure> {
        let source_fingerprint = crate::fingerprint::source(&request.image);
        let mut milestones = vec![Milestone::new(MilestoneKind::Accepted, 0)];
        let resolution = match self.backend.resolve(crate::ResolutionRequest::new(
            &request.operation_id,
            &request.image,
            &source_fingerprint,
        )) {
            Ok(resolution) => resolution,
            Err(failure) => {
                let kind = if append_failure(&mut milestones, failure) {
                    RunFailureKind::Backend {
                        phase: FailurePhase::Resolution,
                        kind: failure.kind(),
                    }
                } else {
                    RunFailureKind::ObservationMismatch
                };
                let receipt = launch_receipt(
                    request,
                    source_fingerprint.clone(),
                    WorkloadEvidence::Unresolved { source_fingerprint },
                    self.backend.kind(),
                    ManagedLaunch::NotReached,
                    milestones,
                    CleanupEvidence::not_owned(),
                    TerminalStatus::Failed,
                );
                return Err(ManagedFailure::operation(operation_failure(
                    kind, receipt, None,
                )));
            }
        };
        let (observed_operation, observed_source, workload, prepared, resolved_at) =
            resolution.into_parts();
        if observed_operation != request.operation_id
            || observed_source != source_fingerprint
            || !append_milestone(
                &mut milestones,
                MilestoneKind::WorkloadResolved,
                resolved_at,
            )
        {
            return Err(ManagedFailure::State(ManagedStateError::OperationConflict));
        }
        let fingerprint = crate::fingerprint::launch(
            &workload,
            &request.instance_id,
            request.machine_name.as_ref(),
            &request.shape,
            request.windowed,
            request.eco_cpu,
        );
        let unbound_fingerprint = fingerprint;
        let fingerprint = match &locked {
            Some(LockedLaunch::Checkpoint {
                checkpoint,
                fork_source: Some(source),
                ..
            }) => {
                self.validate_fork_source(source, request, &workload)?;
                crate::fingerprint::fork(&unbound_fingerprint, checkpoint, source)
            }
            Some(LockedLaunch::Checkpoint {
                checkpoint,
                fork_source: None,
                ..
            }) => crate::fingerprint::restore(&unbound_fingerprint, checkpoint),
            Some(LockedLaunch::Workspace(_)) => {
                let volume = request
                    .volume
                    .as_ref()
                    .ok_or(ManagedFailure::State(ManagedStateError::OperationConflict))?;
                crate::fingerprint::workspace(&unbound_fingerprint, &volume.id)
            }
            None => unbound_fingerprint.clone(),
        };
        // What a stopped machine was allocated as does not say whether it was kept alive, so the
        // start of one is matched against the launch before the option joins it.
        let allocation = fingerprint;
        let fingerprint = if request.keep_alive {
            crate::fingerprint::kept_alive(&allocation)
        } else {
            allocation.clone()
        };
        let intent = LaunchIntent {
            operation_id: request.operation_id.clone(),
            machine_name: request.machine_name.clone(),
            workload: workload.clone(),
            requested_shape: request.shape.clone(),
            backend: self.backend.kind(),
            request_fingerprint: fingerprint.clone(),
        };
        // Held to the answer, so a destroy never reads a record this launch is still serving.
        let restores = matches!(
            &locked,
            Some(LockedLaunch::Checkpoint {
                fork_source: None,
                ..
            })
        );
        let (_turn, admission) = match self.launch_turn(request, &intent, restores)? {
            Err(answer) => (None, answer),
            Ok(turn) => {
                let admission = match &locked {
                    Some(LockedLaunch::Checkpoint {
                        checkpoint,
                        fork_source: None,
                        ..
                    }) => self.admit_restore(
                        request,
                        &intent,
                        Some(checkpoint),
                        resolved_at,
                        &mut milestones,
                    )?,
                    Some(LockedLaunch::Workspace(_)) => self.admit_workspace_start(
                        request,
                        &intent,
                        [&allocation, &unbound_fingerprint],
                        resolved_at,
                        &mut milestones,
                    )?,
                    _ => self.admit_launch(request, &intent, resolved_at, &mut milestones)?,
                };
                (Some(turn), admission)
            }
        };
        let (revision, prior_stop, relaunched) = match admission {
            LaunchAdmission::Proceed(revision, prior_stop, relaunched) => {
                (revision, prior_stop, relaunched)
            }
            // A repeat that now requires a prepared machine is not answered with a machine that
            // was restored on demand: the launch that ran is not the launch this request asks for.
            LaunchAdmission::Replay(receipt)
                if request.require_prepared
                    && receipt.preparation()
                        != &Observation::Observed(PreparationClass::PreparedWorker) =>
            {
                return Err(ManagedFailure::State(ManagedStateError::OperationConflict));
            }
            LaunchAdmission::Replay(receipt) => return Ok(MachineLaunch { receipt: *receipt }),
        };

        let backend_request = crate::LaunchRequest::new(
            &request.operation_id,
            &request.instance_id,
            &workload,
            &prepared,
            &request.shape,
        )
        // The volume the host resolved for this Instance: a machine whose Generation
        // declares one refuses to run without it.
        .with_volume(request.volume.as_ref())
        .with_windowed(request.windowed)
        .with_resume(request.resume.as_deref())
        .with_ephemeral_writeback(request.ephemeral_writeback)
        .with_huge_pages(request.huge_pages)
        .with_dedicated_cpu(request.dedicated_cpu)
        .with_eco_cpu(request.eco_cpu)
        .with_keep_alive(request.keep_alive)
        .with_require_prepared(request.require_prepared);
        let recovery_checkpoint = match &locked {
            Some(LockedLaunch::Checkpoint {
                checkpoint,
                fork_source: None,
                ..
            }) => Some(*checkpoint),
            _ => None,
        };
        let observation = match locked {
            Some(LockedLaunch::Checkpoint {
                checkpoint,
                fork_source,
                lease,
            }) => self
                .backend
                .launch_checkpoint(backend_request, checkpoint, fork_source, lease),
            Some(LockedLaunch::Workspace(lease)) => {
                self.backend.launch_workspace(backend_request, lease)
            }
            None => self.backend.launch(backend_request),
        };
        let launch = match observation {
            Ok(observation) => validate_launch(
                observation,
                &request.operation_id,
                &request.instance_id,
                &workload,
                self.backend.kind(),
                &request.shape,
                resolved_at,
            ),
            Err(failure) => {
                let kind = if append_failure(&mut milestones, failure) {
                    RunFailureKind::Backend {
                        phase: FailurePhase::Launch,
                        kind: failure.kind(),
                    }
                } else {
                    RunFailureKind::ObservationMismatch
                };
                return Err(self.fail_launch(
                    request,
                    &intent,
                    revision,
                    prior_stop,
                    recovery_checkpoint,
                    fingerprint,
                    workload,
                    milestones,
                    kind,
                    relaunched,
                ));
            }
        };
        let Some(launch) = launch else {
            return Err(self.fail_launch(
                request,
                &intent,
                revision,
                prior_stop,
                recovery_checkpoint,
                fingerprint,
                workload,
                milestones,
                RunFailureKind::ObservationMismatch,
                relaunched,
            ));
        };
        // What a launch that cannot publish its machine rolls it back with.
        let unpublished = (fingerprint.clone(), workload.clone(), milestones.clone());
        append_launch(&mut milestones, launch.times);
        let receipt = launch_receipt(
            request,
            fingerprint,
            WorkloadEvidence::Resolved { identity: workload },
            launch.backend,
            ManagedLaunch::Fresh(launch),
            milestones,
            CleanupEvidence::not_owned(),
            TerminalStatus::Ready,
        );
        let mut active = DurableMachine::active(request.instance_id.clone(), receipt.clone());
        if let (Some(previous), DurablePhase::Active { active }) = (&prior_stop, &mut active.phase)
            && let Some(previous_active) = previous.stopped_source(&intent)
        {
            active
                .completed_executions
                .clone_from(&previous_active.completed_executions);
        }
        if let Err(failure) = self.replace_machine(revision, &active) {
            if !is_store_conflict(&failure) {
                return Err(store_operation_failure(&failure, receipt));
            }
            // This launch holds the turn, so the record moved under it only by the mark of a
            // termination that stopped waiting for it. The machine is not published over the
            // mark: it is released here and the launch records its own end at the mark.
            let (fingerprint, workload, milestones) = unpublished;
            return Err(self.fail_launch(
                request,
                &intent,
                revision,
                prior_stop,
                recovery_checkpoint,
                fingerprint,
                workload,
                milestones,
                RunFailureKind::LaunchClaimed,
                relaunched,
            ));
        }
        Ok(MachineLaunch { receipt })
    }
}
