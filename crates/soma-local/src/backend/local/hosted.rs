//! What only a machine held by a process of its own can answer.

use soma::{BackendFailure, CommandEnd, InstanceId};

use super::LocalBackend;

impl LocalBackend {
    /// Only a machine held by a process of its own can outlive the caller of its command.
    pub(super) fn hosted_command_end(&mut self, instance_id: &InstanceId) -> CommandEnd {
        match self {
            #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
            Self::Kvm(backend) => backend.command_end(instance_id),
            #[allow(unreachable_patterns)]
            _ => {
                let _ = instance_id;
                CommandEnd::Unknown
            }
        }
    }

    /// Only the KVM backend can read a running machine; every other one refuses.
    #[cfg_attr(
        not(all(target_os = "linux", target_arch = "x86_64")),
        allow(clippy::unnecessary_wraps)
    )]
    pub(super) fn suspend_hosted(
        &mut self,
        request: soma::SuspendRequest<'_>,
    ) -> Result<soma::SuspendObservation, BackendFailure> {
        match self {
            #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
            Self::Kvm(backend) => backend.suspend(request),
            #[allow(unreachable_patterns)]
            _ => {
                let _ = request;
                Ok(soma::SuspendObservation::Refused)
            }
        }
    }
}
