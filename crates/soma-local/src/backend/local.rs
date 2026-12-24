//! The selected local backend, and the portable Backend it implements.

use std::{any::Any, path::PathBuf};

use soma::{
    Backend, BackendFailure, BackendFailureKind, BackendKind, CleanupObservation, CleanupRequest,
    CommandObservation, ExecutionRequest, FileObservation, FileRequest, GenerationId,
    InspectionObservation, InspectionRequest, InstanceId, LaunchObservation, LaunchRequest,
    OperationId, PtyObservation, PtyRequest, ResolutionObservation, ResolutionRequest,
    SandboxLiveness,
};

use crate::{LocalFailure, LocalFailureKind};

use super::BackendSelection;
use super::docker;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
use super::kvm;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
use super::macos;
use super::selection::resolve_selection;
mod open;
mod storage;

pub(crate) enum LocalBackend {
    Docker(docker::DockerBackend),
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    Macos(macos::MacBackend),
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    Kvm(Box<kvm::KvmBackend>),
}

type PreparedWorkload = Box<dyn Any + Send>;

impl Backend for LocalBackend {
    type PreparedWorkload = PreparedWorkload;

    fn kind(&self) -> BackendKind {
        match self {
            Self::Docker(_) => docker::DockerBackend::kind(),
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            Self::Macos(_) => macos::MacBackend::kind(),
            #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
            Self::Kvm(_) => kvm::KvmBackend::kind(),
        }
    }

    fn resolve(
        &mut self,
        request: ResolutionRequest<'_>,
    ) -> Result<ResolutionObservation<Self::PreparedWorkload>, BackendFailure> {
        match self {
            Self::Docker(backend) => backend.resolve(request),
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            Self::Macos(backend) => backend.resolve_box(request),
            #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
            Self::Kvm(backend) => backend.resolve(request),
        }
    }

    fn launch(
        &mut self,
        request: LaunchRequest<'_, Self::PreparedWorkload>,
    ) -> Result<LaunchObservation, BackendFailure> {
        match self {
            Self::Docker(backend) => backend.launch(&request),
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            Self::Macos(backend) => backend.launch_box(&request),
            #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
            Self::Kvm(backend) => backend.launch(&request),
        }
    }

    fn acquire_restore(
        &self,
        instance: &InstanceId,
    ) -> Result<Box<dyn Any + Send>, BackendFailure> {
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        if let Self::Kvm(backend) = self {
            return backend
                .acquire_restore(instance)
                .map(|lease| Box::new(lease) as Box<dyn Any + Send>);
        }
        let _ = instance;
        Err(BackendFailure::new(BackendFailureKind::Unsupported, 0))
    }

    fn launch_workspace(
        &mut self,
        request: LaunchRequest<'_, Self::PreparedWorkload>,
        lease: &(dyn Any + Send),
    ) -> Result<LaunchObservation, BackendFailure> {
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        if let Self::Kvm(backend) = self {
            let lease = lease
                .downcast_ref::<std::fs::File>()
                .ok_or(BackendFailure::new(BackendFailureKind::Unavailable, 0))?;
            return backend.launch_using(
                &request,
                Some(kvm::LaunchHandoff {
                    checkpoint: None,
                    fork_source: None,
                    lease,
                }),
            );
        }
        let _ = (request, lease);
        Err(BackendFailure::new(BackendFailureKind::Unsupported, 0))
    }

    fn launch_checkpoint(
        &mut self,
        request: LaunchRequest<'_, Self::PreparedWorkload>,
        checkpoint: &OperationId,
        fork_source: Option<&InstanceId>,
        lease: &(dyn Any + Send),
    ) -> Result<LaunchObservation, BackendFailure> {
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        if let Self::Kvm(backend) = self {
            let lease = lease
                .downcast_ref::<std::fs::File>()
                .ok_or(BackendFailure::new(BackendFailureKind::Unavailable, 0))?;
            return backend.launch_using(
                &request,
                Some(kvm::LaunchHandoff {
                    checkpoint: Some(checkpoint),
                    fork_source,
                    lease,
                }),
            );
        }
        let _ = (request, checkpoint, fork_source, lease);
        Err(BackendFailure::new(BackendFailureKind::Unsupported, 0))
    }

    fn check_checkpoint(
        &self,
        instance: &InstanceId,
        checkpoint: &OperationId,
        generation: Option<&GenerationId>,
    ) -> Result<(), BackendFailure> {
        self.openable_checkpoint(instance, checkpoint, generation)
    }

    fn reconcile_checkpoint_launch(
        &mut self,
        instance: &InstanceId,
        operation: &OperationId,
        checkpoint: &OperationId,
        generation: Option<&GenerationId>,
    ) -> Result<(), BackendFailure> {
        self.reconciled_launch(instance, operation, checkpoint, generation)
    }

    fn settle_checkpoint_launch(
        &mut self,
        instance: &InstanceId,
        operation: &OperationId,
    ) -> Result<(), BackendFailure> {
        self.settled_launch(instance, operation)
    }

    fn checkpoint_launch_recorded(
        &mut self,
        instance: &InstanceId,
        operation: &OperationId,
        checkpoint: &OperationId,
        generation: Option<&GenerationId>,
    ) {
        self.recorded_launch(instance, operation, checkpoint, generation);
    }

    fn retains_stopped_checkpoint(&self, instance: &InstanceId) -> Result<bool, BackendFailure> {
        self.holds_published(instance)
    }

    /// Only the KVM backend delivers a command's environment, working directory, user, and
    /// standard input.
    fn delivers_command_context(&self) -> bool {
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        return matches!(self, Self::Kvm(_));
        #[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
        false
    }

    fn execute(
        &mut self,
        request: ExecutionRequest<'_>,
    ) -> Result<CommandObservation, BackendFailure> {
        // A backend that cannot deliver a context would run the command without it, which is a
        // different command, so it refuses before it addresses the machine.
        if !request.command().context().is_empty() && !self.delivers_command_context() {
            return Err(self.unsupported(request.operation_id()));
        }
        match self {
            Self::Docker(backend) => backend.execute(request),
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            Self::Macos(backend) => backend.execute(request),
            #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
            Self::Kvm(backend) => backend.execute(request),
        }
    }

    fn execute_streaming(
        &mut self,
        request: ExecutionRequest<'_>,
        sink: soma::OutputSink<'_>,
    ) -> Result<CommandObservation, BackendFailure> {
        match self {
            // Only the KVM backend observes output while the guest produces it. The others
            // answer a streaming request the way every backend does by default: run the command
            // to its end, then deliver what it retained.
            #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
            Self::Kvm(backend) => backend.execute_streaming(request, sink),
            _ => {
                let observation = self.execute(request)?;
                observation.output().replay(sink);
                Ok(observation)
            }
        }
    }

    fn file(&mut self, request: FileRequest<'_>) -> Result<FileObservation, BackendFailure> {
        match self {
            // Neither of these holds a machine a later process can address, so a filesystem call
            // has nothing to reach and says so rather than answering about a machine that is gone.
            Self::Docker(backend) => Err(backend.unsupported(request.operation_id())),
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            Self::Macos(backend) => Err(backend.unsupported(request.operation_id())),
            #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
            Self::Kvm(backend) => backend.file(request),
        }
    }

    fn pty(&mut self, request: PtyRequest<'_>) -> Result<PtyObservation, BackendFailure> {
        match self {
            // Neither of these reaches a guest session a later process can address, so a
            // terminal call has nothing to open and says so rather than answering about a
            // session that does not exist.
            Self::Docker(backend) => Err(backend.unsupported(request.operation_id())),
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            Self::Macos(backend) => Err(backend.unsupported(request.operation_id())),
            #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
            Self::Kvm(backend) => backend.pty(request),
        }
    }

    fn liveness(&mut self, instance_id: &InstanceId) -> SandboxLiveness {
        match self {
            Self::Docker(_) => docker::DockerBackend::liveness(instance_id),
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            Self::Macos(_) => SandboxLiveness::Unknown,
            #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
            Self::Kvm(backend) => backend.liveness(instance_id),
        }
    }

    fn inspect(
        &mut self,
        request: InspectionRequest<'_>,
    ) -> Result<InspectionObservation, BackendFailure> {
        match self {
            Self::Docker(backend) => backend.inspect(request),
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            Self::Macos(backend) => backend.inspect(request),
            #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
            Self::Kvm(backend) => backend.inspect(request),
        }
    }

    fn cleanup(
        &mut self,
        request: CleanupRequest<'_>,
    ) -> Result<CleanupObservation, BackendFailure> {
        match self {
            Self::Docker(backend) => Ok(backend.cleanup(request)),
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            Self::Macos(backend) => backend.cleanup(request),
            #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
            Self::Kvm(backend) => backend.cleanup(request),
        }
    }

    /// Only the KVM backend can read a running machine; every other one refuses.
    fn suspend(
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
