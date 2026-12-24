//! What a suspension still owes the host, and how it is paid.
//!
//! A machine that was read is `Suspended` even when its release did not complete (ADR 0034), so
//! its record can owe the host something although the Instance has ended. A stop, a destroy, the
//! release of the record and a launch over it all ask the backend for that release again before
//! they do anything else.
//!
//! The record says `Suspended` the whole time. It is replaced once, when the backend confirms, by
//! the same suspension with its cleanup complete. A process that dies while it asks, or a backend
//! that does not confirm, therefore leaves the suspension on record and never a machine that reads
//! as running.

use crate::{
    Backend, InstanceId, Milestone, MilestoneKind, OperationId, OperationKind, StateStore,
    TerminalStatus,
};

use crate::engine::{
    Engine, ManagedFailure, ManagedStateError, RunFailureKind,
    machine_state::{ActiveMachine, DurablePhase, TerminalBasis, VersionedMachine},
    managed_receipt::operation_failure,
    run_evidence::CleanupResult,
};

use super::{
    admission::TerminationAdmission,
    mode::TerminationMode,
    receipt::{durable_with_terminal, ensure_backend, termination_receipt},
};

/// What asking the backend again came to.
enum Asked {
    /// The record is the suspension with its cleanup complete.
    Paid(VersionedMachine),
    /// The record is as it was.
    StillOwed {
        active: Box<ActiveMachine>,
        milestones: Vec<Milestone>,
        cleanup: CleanupResult,
    },
}

/// Whether `phase` is that of a suspension whose machine was not released in full.
pub(in crate::engine) fn owes_release(phase: &DurablePhase) -> bool {
    matches!(
        phase,
        DurablePhase::Terminal { operation: OperationKind::Suspend, receipt, .. }
            if !receipt.cleanup().is_complete()
    )
}

impl<B: Backend, S: StateStore> Engine<B, S> {
    /// Finishes the release `stored` owes, then answers the termination from the paid record as it
    /// answers any suspended Instance. The caller holds the Instance turn.
    pub(super) fn terminate_owed(
        &mut self,
        operation_id: OperationId,
        instance_id: &InstanceId,
        mode: TerminationMode,
        stored: VersionedMachine,
    ) -> Result<crate::ExecutionReceipt, ManagedFailure> {
        let stored = match self.ask_for_owed_release(instance_id, stored)? {
            Asked::Paid(stored) => stored,
            Asked::StillOwed {
                active,
                milestones,
                cleanup,
            } => {
                let workload = active.workload().ok_or(ManagedFailure::StateStore(
                    crate::StateStoreFailureKind::Corrupt,
                ))?;
                let receipt = termination_receipt(
                    &operation_id,
                    instance_id,
                    &active,
                    mode.fingerprint(workload, instance_id),
                    mode,
                    milestones,
                    TerminalStatus::Failed,
                    cleanup.evidence,
                );
                let kind = cleanup
                    .failure_kind
                    .unwrap_or(RunFailureKind::CleanupIncomplete);
                return Err(ManagedFailure::operation(operation_failure(
                    kind, receipt, None,
                )));
            }
        };
        match self.admit_termination(&operation_id, instance_id, mode, stored)? {
            TerminationAdmission::Replay(receipt) => Ok(receipt),
            TerminationAdmission::AlreadyEnded(context) => {
                self.record_ended_destroy(operation_id, instance_id, mode, context)
            }
            _ => Err(ManagedFailure::State(ManagedStateError::MachineStopped)),
        }
    }

    /// Finishes the release the suspension of `instance_id` owes, for the release of its record.
    ///
    /// Returns the record as it then is. It still owes when the backend did not confirm, or when
    /// another operation holds the Instance: this waits for nobody.
    pub(in crate::engine) fn settle_owed_release(
        &mut self,
        instance_id: &InstanceId,
    ) -> Result<Option<VersionedMachine>, ManagedFailure> {
        let turn = self
            .state
            .turn_within(instance_id, std::time::Duration::ZERO)
            .map_err(crate::engine::managed_state::store_failure)?;
        let stored = self.load_machine(instance_id)?;
        match stored {
            Some(stored) if turn.is_some() && owes_release(&stored.machine.phase) => {
                match self.ask_for_owed_release(instance_id, stored)? {
                    Asked::Paid(stored) => Ok(Some(stored)),
                    Asked::StillOwed { .. } => self.load_machine(instance_id),
                }
            }
            stored => Ok(stored),
        }
    }

    /// Finishes the release `stored` owes, for a launch that found the record in its way and holds
    /// the Instance turn. A record that owes nothing, or whose machine another backend had, is
    /// returned as it is.
    ///
    /// # Errors
    ///
    /// [`ManagedStateError::RecoveryRequired`] when the backend did not confirm: the record did
    /// not refuse the launch, so the caller asks again.
    pub(in crate::engine) fn settle_before_launch(
        &mut self,
        instance_id: &InstanceId,
        stored: VersionedMachine,
    ) -> Result<VersionedMachine, ManagedFailure> {
        let here = matches!(
            &stored.machine.phase,
            DurablePhase::Terminal { basis, .. } if matches!(
                basis.as_ref(),
                TerminalBasis::Active { active } if active.backend() == self.backend.kind()
            )
        );
        if !here || !owes_release(&stored.machine.phase) {
            return Ok(stored);
        }
        match self.ask_for_owed_release(instance_id, stored)? {
            Asked::Paid(stored) => Ok(stored),
            Asked::StillOwed { .. } => {
                Err(ManagedFailure::State(ManagedStateError::RecoveryRequired))
            }
        }
    }

    /// Asks the backend again for the cleanup of the suspension `stored`, as that suspension did.
    fn ask_for_owed_release(
        &mut self,
        instance_id: &InstanceId,
        stored: VersionedMachine,
    ) -> Result<Asked, ManagedFailure> {
        let DurablePhase::Terminal {
            basis,
            operation_id,
            request_fingerprint,
            ..
        } = stored.machine.phase
        else {
            return Err(ManagedFailure::State(ManagedStateError::MachineStopped));
        };
        let TerminalBasis::Active { active } = *basis else {
            return Err(ManagedFailure::State(ManagedStateError::MachineStopped));
        };
        ensure_backend(&active, self.backend.kind())?;
        let mode = TerminationMode::Suspend;
        let mut milestones = vec![Milestone::new(MilestoneKind::Accepted, 0)];
        let cleanup = self.perform_cleanup(
            &operation_id,
            instance_id,
            mode.cleanup_reason(false),
            &mut milestones,
        );
        if !cleanup.complete {
            return Ok(Asked::StillOwed {
                active,
                milestones,
                cleanup,
            });
        }
        let receipt = termination_receipt(
            &operation_id,
            instance_id,
            &active,
            request_fingerprint.clone(),
            mode,
            milestones,
            mode.terminal_status(),
            cleanup.evidence,
        );
        let machine = durable_with_terminal(
            instance_id,
            *active,
            mode.operation(),
            operation_id,
            request_fingerprint,
            receipt,
        );
        let revision = self.replace_machine(stored.revision, &machine)?;
        Ok(Asked::Paid(VersionedMachine { revision, machine }))
    }
}
