mod admission;
mod disposition;
mod failure;
mod interrupted;
mod receipt;

use crate::{
    Backend, BackendFailureKind, CleanupEvidence, CommandStatus, Milestone, MilestoneKind,
    Observation, StateStore,
};

use super::{
    Engine, ExecuteMachineRequest, MachineExecution, ManagedFailure, RunFailureKind,
    machine_state::{DurableMachine, DurablePhase, ExecutionTombstone},
    run_evidence::{append_command, append_failure, terminal_status, validate_command},
};

use self::{
    disposition::CommandDisposition,
    receipt::{execution_receipt, store_operation_failure},
};

impl<B: Backend, S: StateStore> Engine<B, S> {
    /// Executes one bounded direct command against an exact managed Instance.
    ///
    /// # Errors
    ///
    /// Returns typed state, durable-store, replay, or evidence-carrying operation failures.
    #[allow(
        clippy::needless_pass_by_value,
        reason = "the use-case boundary takes ownership of its immutable request"
    )]
    pub fn execute_machine(
        &mut self,
        request: ExecuteMachineRequest,
    ) -> Result<MachineExecution, ManagedFailure> {
        self.execute_machine_streaming(request, &mut |_, _| {})
    }

    /// Executes one command like [`Self::execute_machine`] and reports each output chunk to
    /// `sink` while the backend observes it.
    ///
    /// Admission, validation, the receipt and the durable record are exactly `execute_machine`'s,
    /// so a streamed command has the same idempotency and evidence as a buffered one. Chunks are
    /// delivered before the command has been validated, so a caller that must not act on
    /// unverified output waits for the returned execution.
    ///
    /// The Instance turn is held until this returns, so `sink` must bound the time it takes over
    /// the whole command: a destroy waits behind it.
    ///
    /// # Errors
    ///
    /// Returns the typed failures `execute_machine` returns.
    #[allow(
        clippy::needless_pass_by_value,
        reason = "the use-case boundary takes ownership of its immutable request"
    )]
    pub fn execute_machine_streaming(
        &mut self,
        request: ExecuteMachineRequest,
        sink: crate::OutputSink<'_>,
    ) -> Result<MachineExecution, ManagedFailure> {
        let _turn = self
            .operation_turn(&request.instance_id, None, request.caller.as_ref())?
            .ok_or(ManagedFailure::StateStore(
                crate::StateStoreFailureKind::Conflict,
            ))?;
        let admission = self.admit_execution(&request)?;
        let mut milestones = vec![Milestone::new(MilestoneKind::Accepted, 0)];
        let observation = self.backend.execute_streaming(
            crate::ExecutionRequest::new(
                &request.operation_id,
                &request.instance_id,
                &request.command,
                &request.limits,
            )
            .asked_by(request.caller.as_ref()),
            sink,
        );
        let validated = match observation {
            Ok(observation) => validate_command(
                observation,
                &request.operation_id,
                &request.instance_id,
                &request.limits,
                0,
            ),
            Err(failure) => {
                let kind = if append_failure(&mut milestones, failure) {
                    RunFailureKind::Backend {
                        phase: super::FailurePhase::Command,
                        kind: failure.kind(),
                    }
                } else {
                    RunFailureKind::ObservationMismatch
                };
                let disposition = self.refusal_disposition(&request, failure.kind());
                return Err(self.fail_execution(
                    &request,
                    admission,
                    milestones,
                    kind,
                    None,
                    disposition,
                ));
            }
        };
        let Some(validated) = validated else {
            return Err(self.fail_execution(
                &request,
                admission,
                milestones,
                RunFailureKind::ObservationMismatch,
                None,
                CommandDisposition::Unobserved,
            ));
        };
        append_command(&mut milestones, validated.times);
        let status = validated.status;
        // A status the guest agent sent is proof the agent lived to send it, and the agent kills
        // and reaps a command's whole process group before it reports one. So an outcome that
        // did not succeed decides what the caller reads, and never costs the machine.
        if let Some((kind, disposition)) = stopped_command(status) {
            return Err(self.fail_execution(
                &request,
                admission,
                milestones,
                kind,
                Some((validated.output, validated.metadata, status)),
                disposition,
            ));
        }
        let receipt = execution_receipt(
            &request.operation_id,
            &request.instance_id,
            &admission.active,
            admission.fingerprint.clone(),
            milestones,
            terminal_status(status),
            Observation::Observed(validated.metadata),
            CleanupEvidence::not_owned(),
        );
        let tombstone = ExecutionTombstone::from_receipt(&receipt)
            .map_err(|failure| ManagedFailure::StateStore(failure.kind()))?;
        let mut active = admission.active;
        active.record_completed(tombstone);
        let next = durable_with_phase(
            &request.instance_id,
            DurablePhase::Active {
                active: Box::new(active),
            },
        );
        if let Err(failure) = self.persist_machine(admission.revision, &next) {
            return Err(store_operation_failure(
                &failure,
                receipt,
                Some(validated.output),
            ));
        }
        Ok(MachineExecution {
            receipt,
            output: validated.output,
        })
    }

    /// What one backend failure leaves behind.
    ///
    /// A workload that was refused started no process: the runtime would not carry it to the
    /// machine, the machine's turn did not come in time, or the guest agent answered that it would
    /// not start it. Every other backend failure is either one the machine was in the middle of or
    /// one whose state nobody observed, and an unknown machine is released.
    ///
    /// `Unsupported` says two things, and the backend says which. A backend that cannot deliver a
    /// command's context (environment, working directory, user, standard input) refuses a command
    /// that carries one before the machine is addressed. Any other `Unsupported` means the
    /// machine can no longer be served: a bare command is one every backend carries, and a
    /// backend that delivers contexts does not refuse a command for having one.
    fn refusal_disposition(
        &self,
        request: &ExecuteMachineRequest,
        kind: BackendFailureKind,
    ) -> CommandDisposition {
        match kind {
            BackendFailureKind::WorkloadRejected
            | BackendFailureKind::ShapeMisfit
            | BackendFailureKind::GuestAgentOutdated
            | BackendFailureKind::SandboxPaused
            | BackendFailureKind::MachineBusy => CommandDisposition::RefusedBeforeRun,
            BackendFailureKind::Unsupported
                if !request.command.context().is_empty()
                    && !self.backend.delivers_command_context() =>
            {
                CommandDisposition::RefusedBeforeRun
            }
            _ => CommandDisposition::Unobserved,
        }
    }
}

/// What one guest-reported status means, when the command did not simply finish.
///
/// `None` is a command whose result the caller reads: an exit, or a signal that ended it. Those
/// two are what a completed execution may record, so they continue along the success path and
/// their sandbox is kept for the same reason every other keeps it, namely that the guest agent
/// reported them.
const fn stopped_command(status: CommandStatus) -> Option<(RunFailureKind, CommandDisposition)> {
    match status {
        CommandStatus::Exited { .. } | CommandStatus::Signaled { .. } => None,
        CommandStatus::TimedOut => Some((
            RunFailureKind::TimedOut,
            CommandDisposition::StoppedByTheGuest,
        )),
        CommandStatus::OutputLimitExceeded => Some((
            RunFailureKind::OutputLimitExceeded,
            CommandDisposition::StoppedByTheGuest,
        )),
        CommandStatus::SpawnFailed { errno } => Some((
            RunFailureKind::SpawnFailed { errno },
            CommandDisposition::SpawnRefused,
        )),
    }
}

fn durable_with_phase(instance_id: &crate::InstanceId, phase: DurablePhase) -> DurableMachine {
    let launch = match &phase {
        DurablePhase::Active { active }
        | DurablePhase::Executing { active, .. }
        | DurablePhase::Terminating { active, .. } => active.launch_receipt.clone(),
        DurablePhase::Terminal { basis, .. } => match basis.as_ref() {
            super::machine_state::TerminalBasis::Active { active } => active.launch_receipt.clone(),
            super::machine_state::TerminalBasis::Launch { .. } => {
                unreachable!("managed active transitions retain launch evidence")
            }
        },
        DurablePhase::Launching { .. } | DurablePhase::Recovery { .. } => {
            unreachable!("managed active transitions retain launch evidence")
        }
    };
    let mut machine = DurableMachine::active(instance_id.clone(), launch);
    machine.phase = phase;
    machine
}
