//! The same create sent again over the record its earlier attempt left launching.

use crate::{Backend, CleanupReason, Milestone, StateRevision, StateStore};

use crate::engine::{
    Engine, LaunchMachineRequest, ManagedFailure, RunFailureKind,
    machine_state::{DurableMachine, LaunchIntent},
    managed_receipt::{ManagedLaunch, operation_failure},
    managed_state::is_store_conflict,
};

use super::{
    admitted::{Admitted, LaunchAdmission},
    receipt::launch_receipt,
};

impl<B: Backend, S: StateStore> Engine<B, S> {
    /// Rolls the earlier attempt back and admits the repeat against the record's `revision`.
    pub(super) fn admit_repeat(
        &mut self,
        request: &LaunchMachineRequest,
        intent: &LaunchIntent,
        revision: StateRevision,
        relaunched: bool,
        milestones: &mut Vec<Milestone>,
    ) -> Result<LaunchAdmission, ManagedFailure> {
        let admitted = milestones.clone();
        let cleanup = self.perform_cleanup(
            &intent.operation_id,
            &request.instance_id,
            CleanupReason::Rollback,
            milestones,
        );
        if !cleanup.complete {
            let receipt = launch_receipt(
                request,
                intent.request_fingerprint.clone(),
                crate::WorkloadEvidence::Resolved {
                    identity: intent.workload.clone(),
                },
                intent.backend,
                ManagedLaunch::NotReached,
                milestones.clone(),
                cleanup.evidence,
                crate::TerminalStatus::Failed,
            );
            return Err(ManagedFailure::operation(operation_failure(
                cleanup
                    .failure_kind
                    .unwrap_or(RunFailureKind::CleanupIncomplete),
                receipt,
                None,
            )));
        }
        // What the earlier attempt's rollback took is not part of this launch.
        *milestones = admitted;
        match self.replace_machine(
            revision,
            &DurableMachine::launching(request.instance_id.clone(), intent.clone()),
        ) {
            Ok(revision) => Ok(LaunchAdmission::Proceed(Admitted::fresh(
                revision, relaunched,
            ))),
            // This launch holds the turn, so only the mark of a termination that stopped
            // waiting moved the record. The launch ends its record at the mark.
            Err(failure) if is_store_conflict(&failure) => Err(self.fail_launch(
                request,
                intent,
                Admitted::fresh(revision, relaunched),
                None,
                intent.request_fingerprint.clone(),
                intent.workload.clone(),
                std::mem::take(milestones),
                RunFailureKind::LaunchClaimed,
            )),
            Err(failure) => Err(failure),
        }
    }
}
