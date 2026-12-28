//! Launch a managed machine: admit it, launch it on the backend, and record its receipt.

use crate::{Observation, PreparationClass};

use super::{
    Admitted, Backend, CleanupEvidence, DurableMachine, DurablePhase, Engine, FailurePhase,
    LaunchAdmission, LaunchIntent, LaunchMachineRequest, LockedLaunch, MachineLaunch,
    ManagedFailure, ManagedLaunch, ManagedStateError, Milestone, MilestoneKind, RunFailureKind,
    StateStore, TerminalStatus, WorkloadEvidence, append_failure, append_launch, append_milestone,
    launch_receipt, named::LaunchFingerprints, operation_failure, receipt::store_failure_kind,
    validate_launch,
};
use crate::engine::managed_state::is_store_conflict;

/// What a launch whose backend answered with a machine records of itself when it then fails: the
/// guest had started, so the failure must not settle as a launch that never ran.
fn may_have_run(admitted: Admitted) -> Admitted {
    Admitted {
        relaunched: true,
        ..admitted
    }
}

impl<B: Backend, S: StateStore> Engine<B, S> {
    /// Tells the backend that the record holds the machine a same-Instance restore made.
    fn tell_recorded(
        &mut self,
        intent: &LaunchIntent,
        request: &LaunchMachineRequest,
        checkpoint: Option<&crate::OperationId>,
    ) {
        if let Some(checkpoint) = checkpoint {
            self.backend.checkpoint_launch_recorded(
                &request.instance_id,
                &intent.operation_id,
                checkpoint,
                intent.workload.generation_id(),
            );
        }
    }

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
        let LaunchFingerprints {
            unbound,
            allocation,
            request: fingerprint,
        } = self.launch_fingerprints(request, &workload, locked.as_ref())?;
        let intent = LaunchIntent {
            operation_id: request.operation_id.clone(),
            machine_name: request.machine_name.clone(),
            workload: workload.clone(),
            requested_shape: request.shape.clone(),
            backend: self.backend.kind(),
            request_fingerprint: fingerprint.clone(),
        };
        let recovery_checkpoint = match &locked {
            Some(LockedLaunch::Checkpoint {
                checkpoint,
                fork_source: None,
                ..
            }) => Some(*checkpoint),
            _ => None,
        };
        // Held to the answer, so a destroy never reads a record this launch is still serving.
        let restores = recovery_checkpoint.is_some();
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
                        [&allocation, &unbound],
                        resolved_at,
                        &mut milestones,
                    )?,
                    _ => self.admit_launch(request, &intent, resolved_at, &mut milestones)?,
                };
                (Some(turn), admission)
            }
        };
        let admitted = match admission {
            LaunchAdmission::Proceed(admitted) => admitted,
            // A repeat that now requires a prepared machine is not answered with a machine that
            // was restored on demand: the launch that ran is not the launch this request asks for.
            LaunchAdmission::Replay(receipt)
                if request.require_prepared
                    && receipt.preparation()
                        != &Observation::Observed(PreparationClass::PreparedWorker) =>
            {
                return Err(ManagedFailure::State(ManagedStateError::OperationConflict));
            }
            LaunchAdmission::Replay(receipt) => {
                // Also here: the attempt that recorded it may have ended before it said so.
                self.tell_recorded(&intent, request, recovery_checkpoint);
                return Ok(MachineLaunch { receipt: *receipt });
            }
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
        .with_resume(request.resume())
        .with_ephemeral_writeback(request.ephemeral_writeback)
        .with_huge_pages(request.huge_pages)
        .with_cpu_tier(request.cpu_tier)
        .with_keep_alive(request.keep_alive)
        .with_require_prepared(request.require_prepared);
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
                    admitted,
                    recovery_checkpoint,
                    fingerprint,
                    workload,
                    milestones,
                    kind,
                ));
            }
        };
        let Some(launch) = launch else {
            return Err(self.fail_launch(
                request,
                &intent,
                may_have_run(admitted),
                recovery_checkpoint,
                fingerprint,
                workload,
                milestones,
                RunFailureKind::ObservationMismatch,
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
        if let (Some(previous), DurablePhase::Active { active }) =
            (&admitted.prior_stop, &mut active.phase)
            && let Some(previous_active) = previous.stopped_source(&intent)
        {
            active
                .completed_executions
                .clone_from(&previous_active.completed_executions);
        }
        if let Err(failure) = self.replace_machine(admitted.revision, &active) {
            // The caller is told that the launch failed, so its machine is released.
            let mut unrecorded = may_have_run(admitted);
            // This launch holds the turn, so the record moved under it only by the mark of a
            // termination that stopped waiting for it. The machine is not published over the
            // mark: it is released here and the launch records its own end at the mark.
            let kind = if is_store_conflict(&failure) {
                RunFailureKind::LaunchClaimed
            } else {
                // A write that failed may have put the machine on record all the same.
                if let Ok(Some(stored)) = self.load_machine(&request.instance_id)
                    && stored.machine == active
                {
                    unrecorded.revision = stored.revision;
                }
                RunFailureKind::StateStore {
                    kind: store_failure_kind(&failure),
                }
            };
            let (fingerprint, workload, milestones) = unpublished;
            return Err(self.fail_launch(
                request,
                &intent,
                unrecorded,
                recovery_checkpoint,
                fingerprint,
                workload,
                milestones,
                kind,
            ));
        }
        self.tell_recorded(&intent, request, recovery_checkpoint);
        Ok(MachineLaunch { receipt })
    }
}
