//! Two-stage sterile preparation and single-use tenant claim for [`Machine`].
//!
//! A prewarmed jailed worker runs [`Machine::prepare`] once from `State::New` to `State::Prepared`
//! with zero tenant identity, zero writable overlay, zero volume, and zero network endpoint.
//! Later, [`Machine::claim`] consumes `State::Prepared` exactly once, binds the tenant's
//! descriptors, proves authenticated readiness, and enters `State::Ready`.
//! Any failure transitions to `State::Failed` and discards the parked VM so partial authority can
//! never be observed or reused.

use super::{
    Machine, State,
    fault::{lifecycle_failure, operation_capacity_exceeded, operation_conflict},
    launch::{RESTORE_MILESTONES, append_milestones, restore_failure},
};
use crate::{
    CleanupEvidence, Failure, FailureKind, FailurePhase, Generation, Launch, Milestone, Milestones,
    Ready, Recovery, platform::ClaimResources,
};

impl Machine {
    /// Restores one identity-free Generation and parks its paused VM awaiting [`Self::claim`].
    ///
    /// # Errors
    ///
    /// Returns a typed [`Failure`] when the Machine is not in `New` state or sterile restore
    /// fails. Any failure releases the platform's held resources and moves to `Failed`.
    pub fn prepare(&mut self, generation: Generation) -> Result<(), Failure> {
        if self.state != State::New {
            return Err(lifecycle_failure());
        }
        match self.platform.prepare_sterile(&generation) {
            Ok(()) => {
                self.prepared_generation = Some(generation);
                self.state = State::Prepared;
                Ok(())
            }
            Err(failure) => {
                let (kind, phase) = restore_failure(failure);
                let mut milestones = Milestones::default();
                append_milestones(&mut milestones, &RESTORE_MILESTONES, failure.completed());
                milestones.push(Milestone::RollbackStarted);
                self.platform.discard_prepared();
                milestones.push(Milestone::CleanupCompleted);
                self.prepared_generation = None;
                self.state = State::Failed;
                Err(Failure::new(
                    kind,
                    phase,
                    failure.recovery(),
                    milestones,
                    CleanupEvidence::Complete,
                ))
            }
        }
    }

    /// Claims the parked sterile VM for one Instance, attaches its descriptors, and waits for
    /// authenticated command readiness.
    ///
    /// # Errors
    ///
    /// Returns a typed [`Failure`] when the Machine is not prepared for this exact Generation,
    /// descriptors disagree, or guest readiness fails. Any failure rolls back and tears down the
    /// parked VM rather than leaving it claimable again.
    pub fn claim(&mut self, request: Launch, resources: ClaimResources) -> Result<Ready, Failure> {
        match self.operations.replay_launch(&request) {
            Ok(Some(outcome)) => return outcome,
            Err(_) => return Err(operation_conflict()),
            Ok(None) => {}
        }
        if self.state != State::Prepared {
            return Err(lifecycle_failure());
        }
        self.operations
            .ensure_launch_capacity()
            .map_err(|_| operation_capacity_exceeded())?;

        let outcome = self.perform_claim(&request, resources);
        self.operations.record_launch(request, outcome.clone());
        outcome
    }

    /// Discards a parked sterile VM after an inadmissible claim packet so the worker can never be
    /// probed or claimed again.
    pub fn abort_prepared(&mut self) {
        if self.state == State::Prepared {
            self.platform.discard_prepared();
            self.prepared_generation = None;
            self.state = State::Failed;
        }
    }

    fn perform_claim(
        &mut self,
        request: &Launch,
        resources: ClaimResources,
    ) -> Result<Ready, Failure> {
        let prepared = self.prepared_generation.take();
        self.state = State::Launching;
        self.instance_id = Some(request.instance_id());
        let mut milestones = Milestones::default();
        milestones.push(Milestone::RequestAccepted);

        if prepared.as_ref() != Some(request.generation()) || request.huge_pages() {
            return Err(self.rollback_launch_failure(
                request,
                (FailureKind::RestoreFailed, FailurePhase::Restore),
                Recovery::DoNotRetry,
                &mut milestones,
            ));
        }

        let restored = match self.platform.attach_claim_resources(request, resources) {
            Ok(restored) => {
                append_milestones(
                    &mut milestones,
                    &RESTORE_MILESTONES,
                    RESTORE_MILESTONES.len(),
                );
                restored
            }
            Err(failure) => {
                append_milestones(&mut milestones, &RESTORE_MILESTONES, failure.completed());
                return Err(self.rollback_launch_failure(
                    request,
                    restore_failure(failure),
                    failure.recovery(),
                    &mut milestones,
                ));
            }
        };
        let guest = self.authenticate_repair_and_ready(request, restored, &mut milestones)?;

        milestones.push(Milestone::FirstCommandSucceeded);
        milestones.push(Milestone::Ready);
        self.state = State::Ready;
        self.guest = Some(guest);
        Ok(Ready::new(
            request.operation_id(),
            request.instance_id(),
            request.generation().id(),
            request.generation().machine(),
            milestones,
        ))
    }
}
