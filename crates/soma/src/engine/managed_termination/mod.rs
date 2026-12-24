mod admission;
mod claim;
mod kept;
mod mode;
mod never_launched;
pub(super) mod owed;
mod read;
mod receipt;
mod turn;

use std::path::Path;

use crate::{
    Backend, BackendFailureKind, Milestone, MilestoneKind, StateStore, SuspendObservation,
    TerminalStatus,
};

use super::{
    DestroyMachineRequest, Engine, MachineDestroy, MachineStop, MachineSuspend, ManagedFailure,
    ManagedStateError, RunFailureKind, StopMachineRequest, SuspendMachineRequest,
    machine_state::{DurableMachine, DurablePhase},
    managed_receipt::operation_failure,
    managed_state::is_store_conflict,
};

use self::{
    admission::TerminationAdmission,
    mode::TerminationMode,
    receipt::{durable_with_terminal, termination_receipt},
};

impl<B: Backend, S: StateStore> Engine<B, S> {
    /// Gracefully stops an exact managed Instance and retains an exact replay receipt.
    ///
    /// A command the Instance is running finishes first, so this waits as long as that command's
    /// own time limit allows, or as long as [`Self::bound_termination_wait`] says. A caller that
    /// cannot wait asks for [`StopMachineRequest::ending_commands`], or destroys the Instance.
    ///
    /// # Errors
    ///
    /// Returns typed state, store, or evidence-carrying cleanup failures.
    pub fn stop_machine(
        &mut self,
        request: StopMachineRequest,
    ) -> Result<MachineStop, ManagedFailure> {
        self.terminate_machine(
            request.operation_id,
            &request.instance_id,
            (TerminationMode::Graceful, request.ends_commands),
            None,
            &mut || Ok(false),
        )
        .map(|receipt| MachineStop { receipt })
    }

    /// Force-destroys an exact managed Instance and retains an exact replay receipt.
    ///
    /// A command the Instance is running is not waited for: the backend is asked to release the
    /// machine under it. Whether that ends the command at once is the backend's to say; see the
    /// `claim` module for the one that cannot.
    ///
    /// # Errors
    ///
    /// Returns typed state, store, or evidence-carrying cleanup failures.
    pub fn destroy_machine(
        &mut self,
        request: DestroyMachineRequest,
    ) -> Result<MachineDestroy, ManagedFailure> {
        self.terminate_machine(
            request.operation_id,
            &request.instance_id,
            (TerminationMode::Forced, true),
            None,
            &mut || Ok(false),
        )
        .map(|receipt| MachineDestroy { receipt })
    }

    /// Reads an exact managed Instance into a Suspension's staging directory and ends it, with an
    /// exact replay receipt (ADR 0034). A resume is a new Instance.
    ///
    /// # Errors
    ///
    /// Returns [`ManagedFailure::Backend`] with [`BackendFailureKind::Unsupported`] when the
    /// Instance cannot be suspended, and with [`BackendFailureKind::CapacityExhausted`] when the
    /// host may have no room for its Suspension. It keeps running untouched after either. Otherwise the
    /// typed state, store, or evidence-carrying failures a termination returns. A suspension that
    /// was refused, and whose record could not be written back, fails with the store's failure.
    /// When the store could not be written, the machine runs on, and the same request sent again
    /// takes the suspension up. The store's `Conflict` there means that a destroy, or a stop that
    /// ends commands, has taken the record: the same suspension sent again is refused with
    /// [`ManagedStateError::OperationConflict`], and that destroy or stop sent again,
    /// or any other destroy, ends the machine.
    ///
    /// A machine that was read, and whose end the store then refused to record, fails with the
    /// store's failure and a receipt that says `Suspended`: the machine is gone.
    ///
    /// A machine that was read is `Suspended` whatever its release then answered: the capture is
    /// all that is left of it, and the receipt's cleanup evidence says what the host still owes.
    pub fn suspend_machine(
        &mut self,
        request: &SuspendMachineRequest,
    ) -> Result<MachineSuspend, ManagedFailure> {
        self.terminate_machine(
            request.operation_id.clone(),
            &request.instance_id,
            (TerminationMode::Suspend, false),
            Some(&request.staging),
            &mut || Ok(false),
        )
        .map(|receipt| MachineSuspend { receipt })
    }

    fn terminate_machine(
        &mut self,
        operation_id: crate::OperationId,
        instance_id: &crate::InstanceId,
        (mode, ends_commands): (TerminationMode, bool),
        staging: Option<&Path>,
        keeps: &mut kept::Keeps<'_>,
    ) -> Result<crate::ExecutionReceipt, ManagedFailure> {
        // Held to the end, like a command holds it. A live command, launch or termination finishes
        // before this one reads the record, so a record found mid-operation was left by a dead
        // process. One that ends commands claims the record first, and again while it waits.
        let Some(_turn) = self.termination_turn(&operation_id, instance_id, mode, ends_commands)?
        else {
            return self.end_without_the_turn(&operation_id, instance_id, mode, keeps);
        };
        let stored = self
            .load_machine(instance_id)?
            .ok_or(ManagedFailure::State(ManagedStateError::MachineNotFound))?;
        let mode = kept::unless_kept(mode, &stored.machine, keeps)?;
        let mut admission =
            match self.admit_termination(&operation_id, instance_id, mode, stored)? {
                TerminationAdmission::Proceed(admission) => admission,
                TerminationAdmission::Replay(receipt) => return Ok(receipt),
                TerminationAdmission::AlreadyEnded(context) => {
                    return self.record_ended_destroy(operation_id, instance_id, mode, context);
                }
                TerminationAdmission::Owed(stored) => {
                    return self.terminate_owed(operation_id, instance_id, mode, stored);
                }
                TerminationAdmission::NeverLaunched(launch) => {
                    return self.destroy_never_launched(operation_id, instance_id, launch, keeps);
                }
            };
        let mut milestones = vec![Milestone::new(MilestoneKind::Accepted, 0)];
        // A suspension reads the machine before anything is released. A refusal means nothing
        // happened, so the record goes back to active and the Instance keeps running; a failure
        // after the guest acknowledged may have lost the machine, so it is cleaned up and the
        // receipt says Failed rather than Suspended.
        let mut suspend_failed = false;
        let mut captured = false;
        if let (TerminationMode::Suspend, Some(staging)) = (mode, staging) {
            match self.read_machine(&operation_id, instance_id, staging, &mut admission) {
                Ok(SuspendObservation::Suspended) => captured = true,
                Ok(SuspendObservation::Refused) => {
                    self.back_to_active(&operation_id, instance_id, mode, &admission)?;
                    return Err(ManagedFailure::Backend(BackendFailureKind::Unsupported));
                }
                // Its turn never came, or the host has no room for it: the guest was told nothing.
                Err(failure) if failure.kind().suspends_nothing() => {
                    self.back_to_active(&operation_id, instance_id, mode, &admission)?;
                    return Err(ManagedFailure::Backend(failure.kind()));
                }
                Err(_) => suspend_failed = true,
            }
        }
        let cleanup = self.perform_cleanup(
            &operation_id,
            instance_id,
            mode.cleanup_reason(ends_commands),
            &mut milestones,
        );
        let (mode, kept) = match mode {
            TerminationMode::Forced if cleanup.complete => {
                admission.end_of_destroy(instance_id, keeps)?
            }
            mode => (mode, Ok(())),
        };
        let terminal = if captured || (cleanup.complete && !suspend_failed) {
            mode.terminal_status()
        } else {
            TerminalStatus::Failed
        };
        let receipt = termination_receipt(
            &operation_id,
            instance_id,
            &admission.active,
            admission.fingerprint.clone(),
            mode,
            milestones,
            terminal,
            cleanup.evidence,
        );
        if !cleanup.complete && !captured {
            // #173: the machine is still owned, so the record goes back to active and a later destroy
            // retries it. Left terminating, every later request (a new operation id) answered 409 for good.
            // The cleanup's failure stays the answer when that write fails too: a later stop or
            // destroy takes such a record over.
            let _ = self.back_to_active(&operation_id, instance_id, mode, &admission);
            return Err(ManagedFailure::operation(operation_failure(
                cleanup
                    .failure_kind
                    .unwrap_or(RunFailureKind::CleanupIncomplete),
                receipt,
                None,
            )));
        }
        let terminal_state = durable_with_terminal(
            instance_id,
            admission.active,
            mode.operation(),
            operation_id,
            admission.fingerprint,
            receipt.clone(),
        );
        self.record_end(admission.revision, &terminal_state, &receipt, captured)?;
        kept.map(|()| receipt)
    }

    /// Records the destroy of an Instance that had already ended with its cleanup complete.
    ///
    /// Nothing is cleaned a second time: the end already released the machine, so this destroy
    /// owns nothing and says so. The record becomes a destroy, so the same request replays and a
    /// new one is answered the same way.
    fn record_ended_destroy(
        &mut self,
        operation_id: crate::OperationId,
        instance_id: &crate::InstanceId,
        mode: TerminationMode,
        context: admission::TerminationContext,
    ) -> Result<crate::ExecutionReceipt, ManagedFailure> {
        let receipt = termination_receipt(
            &operation_id,
            instance_id,
            &context.active,
            context.fingerprint.clone(),
            mode,
            vec![
                Milestone::new(MilestoneKind::Accepted, 0),
                Milestone::new(MilestoneKind::CleanupStarted, 0),
                Milestone::new(MilestoneKind::CleanupFinished, 0),
            ],
            mode.terminal_status(),
            crate::CleanupEvidence::not_owned(),
        );
        let terminal_state = durable_with_terminal(
            instance_id,
            context.active,
            mode.operation(),
            operation_id,
            context.fingerprint,
            receipt.clone(),
        );
        self.record_end(context.revision, &terminal_state, &receipt, false)?;
        Ok(receipt)
    }

    /// Puts an admitted termination's record back to active, for a machine still owned.
    ///
    /// # Errors
    ///
    /// Returns the store's failure when the record could not be written, and so may still say the
    /// Instance is ending. A caller that answered that the sandbox was kept would be wrong then:
    /// commands are refused until the same request, a stop or a destroy is sent. The store's
    /// `Conflict` says that another termination has taken the record, which only a termination
    /// that may finish that one then ends.
    ///
    /// The write that said the Instance is ending may have been published although it was answered
    /// as failed, and `admission` then holds the revision before it. So a conflict is that of
    /// another termination only when the record is not this one's own.
    fn back_to_active(
        &mut self,
        operation_id: &crate::OperationId,
        instance_id: &crate::InstanceId,
        mode: TerminationMode,
        admission: &admission::TerminationContext,
    ) -> Result<(), ManagedFailure> {
        let mut back =
            DurableMachine::active(instance_id.clone(), admission.active.launch_receipt.clone());
        back.phase = DurablePhase::Active {
            active: Box::new(admission.active.clone()),
        };
        let mut outcome = self.persist_machine(admission.revision, &back);
        if outcome.as_ref().is_err_and(is_store_conflict) {
            let own = admission.terminating(operation_id, instance_id, mode);
            let stored = self.load_machine(instance_id)?;
            if let Some(stored) = stored.filter(|stored| stored.machine == own) {
                outcome = self.persist_machine(stored.revision, &back);
            }
        }
        outcome.map(|_| ())
    }
}
