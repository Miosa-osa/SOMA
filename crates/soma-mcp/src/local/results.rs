//! What a completed operation is reported as.

use soma::TerminalStatus;

use crate::{
    CommandResult, CommandStatus, ExecutionReceipt, MachineResult, MachineState, RuntimeFailure,
    RuntimeFailureKind,
};

pub(super) fn command_result(
    instance: soma::InstanceId,
    evidence: &soma::ExecutionReceipt,
    output: &soma::CapturedOutput,
) -> Result<CommandResult, RuntimeFailure> {
    let status = terminal_status(*evidence.terminal_status())
        .ok_or_else(|| RuntimeFailure::new(RuntimeFailureKind::Internal))?;
    Ok(CommandResult::new(
        instance,
        status,
        output.stdout().to_vec(),
        output.stderr().to_vec(),
        receipt(evidence)?,
    ))
}

pub(super) fn machine_result(
    instance: soma::InstanceId,
    state: MachineState,
    evidence: &soma::ExecutionReceipt,
) -> Result<MachineResult, RuntimeFailure> {
    Ok(MachineResult::new(instance, state, receipt(evidence)?))
}

/// A stop or a destroy, reported as what its receipt says the sandbox ended as.
///
/// A destroy that finds checkpoints published from the sandbox stops it and keeps them.
pub(super) fn ended_result(
    instance: soma::InstanceId,
    evidence: &soma::ExecutionReceipt,
) -> Result<MachineResult, RuntimeFailure> {
    let state = match evidence.terminal_status() {
        TerminalStatus::Destroyed => MachineState::Destroyed,
        TerminalStatus::Stopped | TerminalStatus::Suspended => MachineState::Stopped,
        _ => return Err(RuntimeFailure::new(RuntimeFailureKind::Internal)),
    };
    machine_result(instance, state, evidence)
}

pub(super) fn receipt(
    evidence: &soma::ExecutionReceipt,
) -> Result<ExecutionReceipt, RuntimeFailure> {
    serde_json::to_value(evidence)
        .map_err(|_| RuntimeFailure::new(RuntimeFailureKind::Internal))
        .and_then(|value| {
            ExecutionReceipt::new(value)
                .map_err(|_| RuntimeFailure::new(RuntimeFailureKind::Internal))
        })
}

pub(super) const fn terminal_status(status: TerminalStatus) -> Option<CommandStatus> {
    match status {
        TerminalStatus::Exited { code } => Some(CommandStatus::Exited { code }),
        TerminalStatus::Signaled { signal } => Some(CommandStatus::Signaled { signal }),
        TerminalStatus::TimedOut => Some(CommandStatus::TimedOut),
        TerminalStatus::OutputLimitExceeded => Some(CommandStatus::OutputLimitExceeded),
        _ => None,
    }
}

pub(super) const fn machine_state(state: soma::MachineState) -> MachineState {
    match state {
        soma::MachineState::Ready => MachineState::Ready,
        soma::MachineState::Paused => MachineState::Paused,
        soma::MachineState::Stopping => MachineState::Stopping,
        soma::MachineState::Stopped => MachineState::Stopped,
    }
}
