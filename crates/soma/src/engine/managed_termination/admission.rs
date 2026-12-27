use crate::{Backend, StateStore};

use crate::engine::{
    Engine, ManagedFailure, ManagedStateError,
    machine_state::{
        ActiveMachine, DurableMachine, DurablePhase, LaunchIntent, TerminalBasis, VersionedMachine,
    },
};

use super::{mode::TerminationMode, owed::owes_release, receipt::ensure_backend};

pub(super) enum TerminationAdmission {
    Proceed(TerminationContext),
    Replay(crate::ExecutionReceipt),
    /// A destroy of an Instance that already ended (a failed command, a stop) with its cleanup
    /// complete. The machine owes the host nothing, so the destroy records itself without asking
    /// the backend for anything.
    AlreadyEnded(TerminationContext),
    /// A stop or a destroy of a suspended Instance whose release did not complete. The backend is
    /// asked for it again, under the turn, before the record can answer anything.
    Owed(VersionedMachine),
    /// A destroy of an Instance whose launch never finished.
    NeverLaunched(NeverLaunched),
}

/// A launch that never finished: one left launching (the host restarted under it), or one that
/// failed.
pub(super) struct NeverLaunched {
    pub(super) revision: crate::StateRevision,
    pub(super) intent: Box<LaunchIntent>,
    /// Whether the launch already released the host, as one that failed did. A launch left
    /// launching is rolled back first (SOMA#220).
    pub(super) cleaned: bool,
    /// What a launch left launching was made over: a stopped record, or an imported recovery.
    pub(super) prior: Option<Box<DurableMachine>>,
}

impl TerminationAdmission {
    fn replaying(
        receipt: crate::ExecutionReceipt,
        recorded: &crate::RequestFingerprint,
    ) -> Result<Self, ManagedFailure> {
        if receipt.request_fingerprint() == recorded {
            Ok(Self::Replay(receipt))
        } else {
            Err(ManagedFailure::State(ManagedStateError::OperationConflict))
        }
    }
}

pub(super) struct TerminationContext {
    pub(super) revision: crate::StateRevision,
    pub(super) active: ActiveMachine,
    pub(super) fingerprint: crate::RequestFingerprint,
}

impl<B: Backend, S: StateStore> Engine<B, S> {
    /// Decides a termination from the record `stored`.
    ///
    /// A record that says an operation is under way is read as left by a dead process, so the
    /// caller holds the Instance turn for those. The record of an Instance that has ended, and
    /// an imported recovery, are decided from the record alone and written against its revision.
    pub(super) fn admit_termination(
        &mut self,
        operation_id: &crate::OperationId,
        instance_id: &crate::InstanceId,
        mode: TerminationMode,
        stored: VersionedMachine,
    ) -> Result<TerminationAdmission, ManagedFailure> {
        let stored = self.settled_unless_forced(mode, stored)?;
        let revision = stored.revision;
        // Before any arm that answers from the receipt: it says that the host is still owed. An
        // identity that already ended the Instance is decided below, as it is for any other end.
        if owes_release(&stored.machine.phase)
            && matches!(mode, TerminationMode::Forced | TerminationMode::Graceful)
            && !ended_under(&stored.machine.phase, operation_id)
        {
            return Ok(TerminationAdmission::Owed(stored));
        }
        match stored.machine.phase {
            // Recorded once the machine's turn has come ([`crate::SuspendRequest::begin`]).
            DurablePhase::Active { active } if matches!(mode, TerminationMode::Suspend) => self
                .termination_context(revision, instance_id, mode, active)
                .map(TerminationAdmission::Proceed),
            DurablePhase::Active { active } => {
                self.begin_termination(revision, operation_id, instance_id, mode, active)
            }
            DurablePhase::Terminating {
                active,
                operation,
                operation_id: existing_operation,
                request_fingerprint,
            } if operation == mode.operation() && existing_operation == *operation_id => {
                // The repeat asks the backend to release the machine, so it is the backend that
                // launched it or none.
                let context = self.termination_context(revision, instance_id, mode, active)?;
                if context.fingerprint != request_fingerprint {
                    return Err(ManagedFailure::State(ManagedStateError::OperationConflict));
                }
                Ok(TerminationAdmission::Proceed(context))
            }
            DurablePhase::Terminal {
                operation,
                operation_id: existing_operation,
                request_fingerprint,
                receipt,
                ..
            } if operation == mode.operation() && existing_operation == *operation_id => {
                TerminationAdmission::replaying(*receipt, &request_fingerprint)
            }
            phase @ DurablePhase::Terminal { .. } if ended_under(&phase, operation_id) => {
                self.admit_reused_identity(revision, instance_id, mode, phase)
            }
            // A destroyed Instance is gone, which is also what inspecting it answers. Recording a
            // stop over the destroy would make it read as one that can be started again.
            DurablePhase::Terminal {
                operation: crate::OperationKind::Destroy,
                ..
            } if matches!(mode, TerminationMode::Graceful) => {
                Err(ManagedFailure::State(ManagedStateError::MachineNotFound))
            }
            // A stop of an Instance a stop or a suspension already ended is answered with the
            // operation that ended it (SOMA#220), and the record keeps saying which one it was. A
            // suspension that failed left nothing to resume, so it is not that answer: its machine
            // is recorded as stopped below.
            DurablePhase::Terminal {
                operation: crate::OperationKind::Stop | crate::OperationKind::Suspend,
                receipt,
                ..
            } if matches!(mode, TerminationMode::Graceful)
                && matches!(
                    receipt.terminal_status(),
                    crate::TerminalStatus::Stopped | crate::TerminalStatus::Suspended
                ) =>
            {
                Ok(TerminationAdmission::Replay(*receipt))
            }
            // This caller holds the turn, and nothing proved that the abandoned command is over.
            DurablePhase::Executing {
                active,
                operation_id,
                request_fingerprint,
            } => Err(self.recover_interrupted_execution(
                revision,
                instance_id,
                *active,
                operation_id,
                request_fingerprint,
            )),
            launching @ DurablePhase::Launching { .. } => {
                self.admit_unfinished_launch(operation_id, instance_id, mode, revision, launching)
            }
            // An Instance a command already took down (or another end with its cleanup complete)
            // is destroyed, or stopped, without asking the backend for anything (SOMA#220).
            DurablePhase::Terminal { basis, receipt, .. }
                if matches!(mode, TerminationMode::Forced | TerminationMode::Graceful)
                    && receipt.cleanup().is_complete() =>
            {
                self.admit_ended_destroy(revision, instance_id, mode, *basis)
            }
            DurablePhase::Terminal { .. } | DurablePhase::Recovery { .. } => {
                Err(ManagedFailure::State(ManagedStateError::MachineStopped))
            }
            // This caller holds the Instance turn, so the termination that wrote this record died
            // before it finished. Its cleanup is run again under this operation; refusing it left
            // the Instance unreachable to every caller without the original identity.
            DurablePhase::Terminating {
                active,
                operation,
                operation_id: existing,
                ..
            } if mode.may_finish(operation, existing == *operation_id) => {
                self.begin_termination(revision, operation_id, instance_id, mode, active)
            }
            DurablePhase::Terminating { .. } => {
                Err(ManagedFailure::State(ManagedStateError::OperationConflict))
            }
        }
    }

    /// Admits a request whose identity already names a different operation that ended the Instance.
    ///
    /// The destroy of an Instance that is kept is recorded as a stop under the destroy's own
    /// identity ([`Engine::destroy_machine_unless_kept`]). Once the checkpoints are gone the same
    /// destroy is repeated, and it finishes here instead of conflicting with the stop it was
    /// recorded as, which no repeat could ever get past (ADR 0104). Any other reuse conflicts.
    fn admit_reused_identity(
        &self,
        revision: crate::StateRevision,
        instance_id: &crate::InstanceId,
        mode: TerminationMode,
        phase: DurablePhase,
    ) -> Result<TerminationAdmission, ManagedFailure> {
        match phase {
            DurablePhase::Terminal {
                operation: crate::OperationKind::Stop,
                basis,
                receipt,
                ..
            } if matches!(mode, TerminationMode::Forced)
                && receipt.cleanup().is_complete()
                && matches!(receipt.terminal_status(), crate::TerminalStatus::Stopped) =>
            {
                self.admit_ended_destroy(revision, instance_id, mode, *basis)
            }
            _ => Err(ManagedFailure::State(ManagedStateError::OperationConflict)),
        }
    }

    /// Records that this operation is ending the machine, before anything is released.
    pub(super) fn begin_termination(
        &mut self,
        revision: crate::StateRevision,
        operation_id: &crate::OperationId,
        instance_id: &crate::InstanceId,
        mode: TerminationMode,
        active: Box<ActiveMachine>,
    ) -> Result<TerminationAdmission, ManagedFailure> {
        let mut context = self.termination_context(revision, instance_id, mode, active)?;
        let terminating = context.terminating(operation_id, instance_id, mode);
        context.revision = self.replace_machine(revision, &terminating)?;
        Ok(TerminationAdmission::Proceed(context))
    }

    fn termination_context(
        &self,
        revision: crate::StateRevision,
        instance_id: &crate::InstanceId,
        mode: TerminationMode,
        active: Box<ActiveMachine>,
    ) -> Result<TerminationContext, ManagedFailure> {
        ensure_backend(&active, self.backend.kind())?;
        let workload = active.workload().ok_or(ManagedFailure::StateStore(
            crate::StateStoreFailureKind::Corrupt,
        ))?;
        let fingerprint = mode.fingerprint(workload, instance_id);
        Ok(TerminationContext {
            revision,
            active: *active,
            fingerprint,
        })
    }
}

impl<B: Backend, S: StateStore> Engine<B, S> {
    /// Admits the destroy of an Instance whose end already cleaned it up.
    ///
    /// Before this, one whose command took the machine down answered every destroy with 409.
    fn admit_ended_destroy(
        &self,
        revision: crate::StateRevision,
        instance_id: &crate::InstanceId,
        mode: TerminationMode,
        basis: TerminalBasis,
    ) -> Result<TerminationAdmission, ManagedFailure> {
        let active = match basis {
            TerminalBasis::Active { active } => active,
            TerminalBasis::Launch { .. } if !matches!(mode, TerminationMode::Forced) => {
                return Err(ManagedFailure::State(ManagedStateError::MachineStopped));
            }
            TerminalBasis::Launch { intent, .. } => {
                return Ok(TerminationAdmission::NeverLaunched(NeverLaunched {
                    revision,
                    intent,
                    cleaned: true,
                    prior: None,
                }));
            }
        };
        self.termination_context(revision, instance_id, mode, active)
            .map(TerminationAdmission::AlreadyEnded)
    }
}

/// Whether `phase` is the end of the Instance recorded under `operation_id`.
fn ended_under(phase: &DurablePhase, operation_id: &crate::OperationId) -> bool {
    matches!(phase, DurablePhase::Terminal { operation_id: existing, .. } if existing == operation_id)
}

impl TerminationContext {
    /// The record that says `operation_id` is ending the machine.
    pub(super) fn terminating(
        &self,
        operation_id: &crate::OperationId,
        instance_id: &crate::InstanceId,
        mode: TerminationMode,
    ) -> DurableMachine {
        let launch = self.active.launch_receipt.clone();
        let mut machine = DurableMachine::active(instance_id.clone(), launch);
        machine.phase = DurablePhase::Terminating {
            active: Box::new(self.active.clone()),
            operation: mode.operation(),
            operation_id: operation_id.clone(),
            request_fingerprint: self.fingerprint.clone(),
        };
        machine
    }
}
