//! What a same-Instance restore reads and leaves in host storage, which only KVM machines have.

#![cfg_attr(
    not(all(target_os = "linux", target_arch = "x86_64")),
    allow(clippy::unnecessary_wraps)
)]

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
use soma::BackendFailureKind;
use soma::{BackendFailure, GenerationId, InstanceId, OperationId};

use super::LocalBackend;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
use super::kvm;

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn stated(generation: Option<&GenerationId>) -> Result<&GenerationId, BackendFailure> {
    generation.ok_or(BackendFailure::new(BackendFailureKind::WorkloadRejected, 0))
}

impl LocalBackend {
    pub(super) fn openable_checkpoint(
        &self,
        instance: &InstanceId,
        checkpoint: &OperationId,
        generation: Option<&GenerationId>,
    ) -> Result<(), BackendFailure> {
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        if matches!(self, Self::Kvm(_)) {
            return kvm::check_checkpoint(instance, checkpoint, stated(generation)?)
                .map_err(|kind| BackendFailure::new(kind, 0));
        }
        let _ = (self, instance, checkpoint, generation);
        Ok(())
    }

    pub(super) fn reconciled_launch(
        &self,
        instance: &InstanceId,
        operation: &OperationId,
        checkpoint: &OperationId,
        generation: Option<&GenerationId>,
    ) -> Result<(), BackendFailure> {
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        if matches!(self, Self::Kvm(_)) {
            return kvm::reconcile_checkpoint_launch(
                instance,
                operation,
                checkpoint,
                stated(generation)?,
            )
            .map_err(|kind| BackendFailure::new(kind, 0));
        }
        let _ = (self, instance, operation, checkpoint, generation);
        Ok(())
    }

    pub(super) fn settled_launch(
        &self,
        instance: &InstanceId,
        operation: &OperationId,
    ) -> Result<(), BackendFailure> {
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        if matches!(self, Self::Kvm(_)) {
            return kvm::settle_checkpoint_launch(instance, operation)
                .map_err(|kind| BackendFailure::new(kind, 0));
        }
        let _ = (self, instance, operation);
        Ok(())
    }

    pub(super) fn recorded_launch(
        &self,
        instance: &InstanceId,
        operation: &OperationId,
        checkpoint: &OperationId,
        generation: Option<&GenerationId>,
    ) {
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        if let (Self::Kvm(_), Some(generation)) = (self, generation) {
            kvm::checkpoint_launch_recorded(instance, operation, checkpoint, generation);
        }
        let _ = (self, instance, operation, checkpoint, generation);
    }

    pub(super) fn holds_published(&self, instance: &InstanceId) -> Result<bool, BackendFailure> {
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        if matches!(self, Self::Kvm(_)) {
            return kvm::has_published(instance)
                .map_err(|_| BackendFailure::new(BackendFailureKind::Unavailable, 0));
        }
        let _ = (self, instance);
        Ok(false)
    }
}
