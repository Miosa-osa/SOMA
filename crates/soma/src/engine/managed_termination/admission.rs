use crate::{Backend, StateStore};

use crate::engine::{
    Engine, ManagedFailure, ManagedStateError,
    machine_state::{ActiveMachine, DurableMachine, DurablePhase, LaunchIntent, TerminalBasis},
};

use super::mode::TerminationMode;

pub(super) enum TerminationAdmission {
    Proceed(TerminationContext),
    Replay(crate::ExecutionReceipt),
    /// A destroy of an Instance that already ended (a failed command, a stop) with its cleanup
    /// complete. The machine owes the host nothing, so the destroy records itself without asking
    /// the backend for anything.
    AlreadyEnded(TerminationContext),
    /// A destroy of an Instance whose launch never finished: one left launching (the host restarted
    /// under it), or one whose launch failed. `cleaned` says the failed launch already released
    /// the host; a launch left launching is rolled back first (SOMA#220).
    NeverLaunched {
        revision: crate::StateRevision,
        intent: Box<LaunchIntent>,
        cleaned: bool,
    },
}

pub(super) struct TerminationContext {
    pub(super) revision: crate::StateRevision,
    pub(super) active: ActiveMachine,
    pub(super) fingerprint: crate::RequestFingerprint,
}

impl<B: Backend, S: StateStore> Engine<B, S> {
    pub(super) fn admit_termination(
        &mut self,
        operation_id: &crate::OperationId,
        instance_id: &crate::InstanceId,
        mode: TerminationMode,
    ) -> Result<TerminationAdmission, ManagedFailure> {
        let stored = self
            .load_machine(instance_id)?
            .ok_or(ManagedFailure::State(ManagedStateError::MachineNotFound))?;
        let revision = stored.revision;
        match stored.machine.phase {
            DurablePhase::Active { active } => {
                self.begin_termination(revision, operation_id, instance_id, mode, active)
            }
            DurablePhase::Terminating {
                active,
                operation,
                operation_id: existing_operation,
                request_fingerprint,
            } if operation == mode.operation() && existing_operation == *operation_id => {
                let expected = mode.fingerprint(
                    active.workload().ok_or(ManagedFailure::StateStore(
                        crate::StateStoreFailureKind::Corrupt,
                    ))?,
                    instance_id,
                );
                if expected != request_fingerprint {
                    return Err(ManagedFailure::State(ManagedStateError::OperationConflict));
                }
                // The repeat asks the backend to release the machine, so it is the backend that
                // launched it or none.
                ensure_backend(&active, self.backend.kind())?;
                Ok(TerminationAdmission::Proceed(TerminationContext {
                    revision,
                    active: *active,
                    fingerprint: request_fingerprint,
                }))
            }
            DurablePhase::Terminal {
                operation,
                operation_id: existing_operation,
                request_fingerprint,
                receipt,
                ..
            } if operation == mode.operation() && existing_operation == *operation_id => {
                let expected = receipt.request_fingerprint();
                if expected == &request_fingerprint {
                    Ok(TerminationAdmission::Replay(*receipt))
                } else {
                    Err(ManagedFailure::State(ManagedStateError::OperationConflict))
                }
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
            // This caller holds the Instance turn, so the process that ran the command is gone.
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
            DurablePhase::Launching { intent, .. } => never_launched(mode, revision, intent),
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
    /// A host that keeps an Instance's checkpoints answers its destroy with a stop under the
    /// destroy's own identity (`MachineDestroy::from_stop`). Once the checkpoints are gone the same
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
        ensure_backend(&active, self.backend.kind())?;
        let workload = active.workload().ok_or(ManagedFailure::StateStore(
            crate::StateStoreFailureKind::Corrupt,
        ))?;
        let fingerprint = mode.fingerprint(workload, instance_id);
        let terminating = durable_with_phase(
            instance_id,
            DurablePhase::Terminating {
                active: active.clone(),
                operation: mode.operation(),
                operation_id: operation_id.clone(),
                request_fingerprint: fingerprint.clone(),
            },
        );
        let revision = self.replace_machine(revision, &terminating)?;
        Ok(TerminationAdmission::Proceed(TerminationContext {
            revision,
            active: *active,
            fingerprint,
        }))
    }
}

impl<B: Backend, S: StateStore> Engine<B, S> {
    /// Admits the destroy of an Instance whose end already cleaned it up.
    ///
    /// Before this, a sandbox whose command took the machine down answered every destroy with
    /// 409 for good, so a caller could never let go of it.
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
                return Ok(TerminationAdmission::NeverLaunched {
                    revision,
                    intent,
                    cleaned: true,
                });
            }
        };
        ensure_backend(&active, self.backend.kind())?;
        let workload = active.workload().ok_or(ManagedFailure::StateStore(
            crate::StateStoreFailureKind::Corrupt,
        ))?;
        let fingerprint = mode.fingerprint(workload, instance_id);
        Ok(TerminationAdmission::AlreadyEnded(TerminationContext {
            revision,
            active: *active,
            fingerprint,
        }))
    }
}

/// Whether `phase` is the end of the Instance recorded under `operation_id`.
fn ended_under(phase: &DurablePhase, operation_id: &crate::OperationId) -> bool {
    matches!(phase, DurablePhase::Terminal { operation_id: existing, .. } if existing == operation_id)
}

/// A destroy of a launch left launching rolls it back; any other request waits for recovery.
fn never_launched(
    mode: TerminationMode,
    revision: crate::StateRevision,
    intent: Box<LaunchIntent>,
) -> Result<TerminationAdmission, ManagedFailure> {
    if matches!(mode, TerminationMode::Forced) {
        Ok(TerminationAdmission::NeverLaunched {
            revision,
            intent,
            cleaned: false,
        })
    } else {
        Err(ManagedFailure::State(ManagedStateError::RecoveryRequired))
    }
}

fn durable_with_phase(instance_id: &crate::InstanceId, phase: DurablePhase) -> DurableMachine {
    let launch = match &phase {
        DurablePhase::Terminating { active, .. } => active.launch_receipt.clone(),
        _ => unreachable!(),
    };
    let mut machine = DurableMachine::active(instance_id.clone(), launch);
    machine.phase = phase;
    machine
}

fn ensure_backend(
    active: &ActiveMachine,
    backend: crate::BackendKind,
) -> Result<(), ManagedFailure> {
    if active.backend() == backend {
        Ok(())
    } else {
        Err(ManagedFailure::StateStore(
            crate::StateStoreFailureKind::Corrupt,
        ))
    }
}
