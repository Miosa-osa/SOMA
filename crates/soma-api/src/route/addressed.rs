//! Which existing sandbox a route acts on.

use super::{InstanceId, Route};

impl Route {
    /// The existing sandbox this route acts on, if it acts on one.
    ///
    /// A route that names one is answered only to the tenant that owns it. Every route is listed,
    /// with no default arm, so a new one does not compile until it says which it is.
    pub(crate) const fn addressed(&self) -> Option<&InstanceId> {
        match self {
            Self::GetSandbox(id)
            | Self::StopSandbox(id)
            | Self::PauseSandbox(id)
            | Self::ResumeSandbox(id)
            | Self::CheckpointSandbox(id)
            | Self::ListCheckpoints(id)
            | Self::DiscardCheckpoint(id)
            | Self::RestoreSandbox(id)
            | Self::ForkSandbox(id)
            | Self::SuspendSandbox(id)
            | Self::Autosize(id, _)
            | Self::DestroySandbox(id)
            | Self::RunCommand(id)
            | Self::Filesystem(id, _)
            | Self::Terminal(id, _)
            | Self::Tunnel(id, _)
            | Self::Network(id, _)
            | Self::Resources(id, _) => Some(id),
            // A volume route is authorized by the volume's owner, and by that of the sandbox its
            // body names; a suspension by the tenant it was sealed for. Their handlers do both.
            Self::Volume(..)
            | Self::ResumeSuspension(_)
            | Self::DestroySuspension(_)
            // The caller's own list, a sandbox that does not exist yet, and the host's own state.
            | Self::ListSandboxes
            | Self::CreateSandbox
            | Self::Capacity
            | Self::Prewarm(_)
            | Self::PrunePrepared
            | Self::ListPrepared
            | Self::PublishPrepared
            | Self::CheckpointTransfer(_)
            | Self::KeptCheckpoints
            | Self::Version => None,
        }
    }
}
