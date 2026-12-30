//! A lease forwards checkpoint, suspension and volume calls to the facade it holds.

use std::ops::DerefMut as _;

use super::FacadeLease;
use crate::facade::{LifecycleOutcome, SandboxFacade, SandboxStorage};

impl<F: SandboxFacade> SandboxStorage for FacadeLease<F> {
    fn checkpoint_owner(
        &mut self,
        instance: &soma::InstanceId,
    ) -> Result<Option<soma::MachineName>, soma::ManagedFailure> {
        self.deref_mut().checkpoint_owner(instance)
    }

    fn owners(&self) -> Option<&crate::owners::Owners> {
        (**self).owners()
    }

    fn termination_interrupted(
        &mut self,
        instance_id: &soma::InstanceId,
    ) -> Result<bool, soma::ManagedFailure> {
        self.deref_mut().termination_interrupted(instance_id)
    }

    fn suspend(
        &mut self,
        request: &soma_local::SuspendRequest,
    ) -> Result<soma_local::Suspended, soma_local::SuspensionFailure> {
        self.deref_mut().suspend(request)
    }

    fn resume_suspension(
        &mut self,
        request: &soma_local::ResumeRequest,
    ) -> Result<LifecycleOutcome, soma_local::SuspensionFailure> {
        self.deref_mut().resume_suspension(request)
    }

    fn earlier_resume(
        &mut self,
        suspension_id: &str,
        operation: &soma::OperationId,
    ) -> Result<Option<soma_local::EarlierResume>, soma_local::SuspensionFailure> {
        self.deref_mut().earlier_resume(suspension_id, operation)
    }

    fn suspension_tenant(
        &mut self,
        suspension_id: &str,
    ) -> Result<String, soma_local::SuspensionFailure> {
        self.deref_mut().suspension_tenant(suspension_id)
    }

    fn suspension_holds(
        &mut self,
    ) -> Result<soma_local::InstanceHolds, soma_local::SuspensionFailure> {
        self.deref_mut().suspension_holds()
    }

    fn discard_suspension(
        &mut self,
        suspension_id: &str,
    ) -> Result<(), soma_local::SuspensionFailure> {
        self.deref_mut().discard_suspension(suspension_id)
    }

    fn checkpoint(
        &mut self,
        instance: &soma::InstanceId,
        operation: &soma::OperationId,
        flush_millis: Option<u32>,
    ) -> Result<soma_local::CheckpointReceipt, soma_local::CheckpointFailure> {
        self.deref_mut()
            .checkpoint(instance, operation, flush_millis)
    }

    fn checkpoints(
        &mut self,
        instance: &soma::InstanceId,
    ) -> Result<Vec<soma_local::CheckpointReceipt>, soma_local::CheckpointFailure> {
        self.deref_mut().checkpoints(instance)
    }

    fn checkpoint_guest(&self, taken: &soma_local::CheckpointReceipt) -> soma::CheckpointGuest {
        (**self).checkpoint_guest(taken)
    }

    fn record_checkpoint_tenants(&self, owner: &dyn Fn(&soma::InstanceId) -> Option<String>) {
        (**self).record_checkpoint_tenants(owner);
    }

    fn checkpoint_tenant(
        &self,
        instance: &soma::InstanceId,
    ) -> Result<Option<String>, soma_local::CheckpointFailure> {
        (**self).checkpoint_tenant(instance)
    }

    fn tenant_storage(&self) -> Option<&dyn crate::TenantStorage> {
        (**self).tenant_storage()
    }

    fn discard_checkpoint(
        &mut self,
        instance: &soma::InstanceId,
        checkpoint: &soma::OperationId,
        state_digest: &soma::GenerationId,
    ) -> Result<(), soma_local::CheckpointFailure> {
        self.deref_mut()
            .discard_checkpoint(instance, checkpoint, state_digest)
    }

    fn finish_checkpoint_discards(
        &mut self,
        instance: &soma::InstanceId,
    ) -> Result<(), soma_local::CheckpointFailure> {
        self.deref_mut().finish_checkpoint_discards(instance)
    }

    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    fn open_checkpoint_export(
        &mut self,
        owner: &soma::MachineName,
        receipt: &soma_local::CheckpointReceipt,
    ) -> Result<soma_local::CheckpointExport, soma_local::CheckpointFailure> {
        self.deref_mut().open_checkpoint_export(owner, receipt)
    }

    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    fn commit_checkpoint_import(
        &mut self,
        owner: &soma::MachineName,
        receipt: &soma_local::CheckpointReceipt,
        stage: &soma_local::ImportStage,
        absent: bool,
    ) -> Result<(), soma_local::CheckpointFailure> {
        self.deref_mut()
            .commit_checkpoint_import(owner, receipt, stage, absent)
    }

    fn volume(
        &mut self,
        operation: crate::volumes::VolumeOperation,
        body: &crate::volumes::VolumeBody,
    ) -> Result<crate::volumes::VolumeReport, crate::volumes::VolumeFailure> {
        self.deref_mut().volume(operation, body)
    }

    fn volume_owned(
        &mut self,
        instance: &str,
        limit: Option<std::time::Duration>,
    ) -> Result<Option<crate::volumes::OwnedVolume>, crate::volumes::VolumeFailure> {
        self.deref_mut().volume_owned(instance, limit)
    }

    fn volume_gone(
        &mut self,
        volume: &str,
        limit: std::time::Duration,
    ) -> Result<bool, crate::volumes::VolumeFailure> {
        self.deref_mut().volume_gone(volume, limit)
    }

    fn unfinished_restore(
        &mut self,
        instance: &soma::InstanceId,
        volume: &[u8; 16],
    ) -> Result<bool, soma::ManagedFailure> {
        self.deref_mut().unfinished_restore(instance, volume)
    }

    fn volume_binding(
        &mut self,
        instance: &str,
    ) -> Result<crate::volumes::VolumeBinding, crate::volumes::VolumeFailure> {
        self.deref_mut().volume_binding(instance)
    }

    fn attach_data_volume(
        &mut self,
        instance: &soma::InstanceId,
        request: &soma_hostd::DataVolumeStageRequest,
    ) -> Result<soma_local::ExtraVolumeSuccess, soma_local::ExtraVolumeFailure> {
        self.deref_mut().attach_data_volume(instance, request)
    }

    fn detach_data_volume(
        &mut self,
        instance: &soma::InstanceId,
        request: &soma_hostd::DataVolumeSlotRequest,
    ) -> Result<soma_local::ExtraVolumeSuccess, soma_local::ExtraVolumeFailure> {
        self.deref_mut().detach_data_volume(instance, request)
    }

    fn destroy_data_volume(
        &mut self,
        request: &soma_hostd::DataVolumeDestroyRequest,
    ) -> Result<crate::volumes::VolumeReport, crate::volumes::VolumeFailure> {
        self.deref_mut().destroy_data_volume(request)
    }

    fn data_volumes_for_instance(
        &mut self,
        instance: &str,
    ) -> Result<Vec<soma_hostd::DataVolumeEntry>, crate::volumes::VolumeFailure> {
        self.deref_mut().data_volumes_for_instance(instance)
    }
}
