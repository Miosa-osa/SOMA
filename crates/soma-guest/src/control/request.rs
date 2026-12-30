use crate::{
    ExtraVolumeRequest, FileRequest, GuestCommand, HoldRequest, OperationId, PtyRequest,
    WorkspaceAction,
};

/// One lifecycle-validated request received by the trusted guest agent.
#[derive(Debug, Eq, PartialEq)]
pub enum GuestRequest {
    /// Complete certified repair and report it.
    Prepare {
        /// Exact Launch operation bound into the authenticated session.
        operation: OperationId,
    },
    /// Execute one validated shell-free command.
    Execute {
        /// Exact Execute operation identity.
        operation: OperationId,
        /// Validated bounded direct command.
        command: GuestCommand,
    },
    /// Perform one bounded filesystem request and answer it with exactly one outcome.
    File {
        /// Exact filesystem operation identity.
        operation: OperationId,
        /// The decoded request, whose path this protocol has already bounded.
        request: FileRequest,
    },
    /// Perform one interactive terminal request and answer it with exactly one outcome.
    Pty {
        /// Exact terminal operation identity.
        operation: OperationId,
        /// The decoded request, whose dimensions and chunk this protocol has already bounded.
        request: PtyRequest,
    },
    /// Change the mount state of the declared workspace.
    Workspace {
        /// Identity of the accepted mount operation.
        operation: OperationId,
        /// Requested change.
        action: WorkspaceAction,
    },
    /// Hold the workload still for a capture, or release it.
    Hold {
        /// Identity of the accepted operation.
        operation: OperationId,
        /// Requested change.
        request: HoldRequest,
    },
    /// Change the mount state of one declared extra data-volume slot.
    ExtraVolume {
        /// Identity of the accepted mount operation.
        operation: OperationId,
        /// Targeted slot and requested change.
        request: ExtraVolumeRequest,
    },
    /// Stop the trusted guest agent.
    Shutdown {
        /// Exact Stop operation identity.
        operation: OperationId,
    },
    /// Retire this session and park at the suspension point, keeping every process.
    Suspend {
        /// Exact Suspend operation identity.
        operation: OperationId,
    },
}
