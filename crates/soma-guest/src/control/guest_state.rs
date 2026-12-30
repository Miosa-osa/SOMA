use crate::OperationId;

use super::{error::ControlStage, exchange::OutputAccounting};

pub(super) enum GuestState {
    AwaitPrepare(OperationId),
    PrepareReporting(OperationId),
    RepairedIdle,
    ExecuteStreaming(ActiveExchange),
    FilePending(OperationId),
    WorkspacePending(OperationId),
    ExtraVolumePending(OperationId),
    PtyPending(OperationId),
    HoldPending(OperationId),
    ShutdownPending(OperationId),
    SuspendPending(OperationId),
}

pub(super) struct ActiveExchange {
    pub(super) operation: OperationId,
    pub(super) accounting: OutputAccounting,
}

pub(super) fn active_stage(state: &GuestState) -> ControlStage {
    match state {
        GuestState::AwaitPrepare(_) | GuestState::PrepareReporting(_) => ControlStage::Repair,
        GuestState::RepairedIdle | GuestState::ExecuteStreaming(_) => ControlStage::Execute,
        GuestState::FilePending(_) => ControlStage::File,
        GuestState::WorkspacePending(_) => ControlStage::Workspace,
        GuestState::ExtraVolumePending(_) => ControlStage::ExtraVolume,
        GuestState::PtyPending(_) => ControlStage::Pty,
        GuestState::HoldPending(_) => ControlStage::Hold,
        GuestState::ShutdownPending(_) => ControlStage::Shutdown,
        GuestState::SuspendPending(_) => ControlStage::Suspend,
    }
}

pub(super) fn receive_stage(state: &GuestState) -> ControlStage {
    match state {
        GuestState::AwaitPrepare(_) => ControlStage::Repair,
        GuestState::RepairedIdle => ControlStage::Execute,
        _ => active_stage(state),
    }
}
