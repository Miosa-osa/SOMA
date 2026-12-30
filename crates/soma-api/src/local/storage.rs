//! The checkpoint, suspension and volume half of the production facade.

use super::{LocalFacade, lifecycle};
use crate::facade::{
    LifecycleOutcome, OwnedVolume, SandboxStorage, VolumeBinding, VolumeBody, VolumeFailure,
    VolumeOperation, VolumeReport,
};
use crate::owners::Owners;

impl SandboxStorage for LocalFacade {
    fn checkpoint_owner(
        &mut self,
        instance: &soma::InstanceId,
    ) -> Result<Option<soma::MachineName>, soma::ManagedFailure> {
        self.runtime.checkpoint_owner(instance)
    }

    fn owners(&self) -> Option<&Owners> {
        Some(&self.owners)
    }

    fn termination_interrupted(
        &mut self,
        instance_id: &soma::InstanceId,
    ) -> Result<bool, soma::ManagedFailure> {
        self.runtime.termination_interrupted(instance_id)
    }

    fn suspend(
        &mut self,
        request: &soma_local::SuspendRequest,
    ) -> Result<soma_local::Suspended, soma_local::SuspensionFailure> {
        self.runtime.suspend_machine(request)
    }

    fn resume_suspension(
        &mut self,
        request: &soma_local::ResumeRequest,
    ) -> Result<LifecycleOutcome, soma_local::SuspensionFailure> {
        let outcome = self.runtime.resume_suspension(request)?;
        Ok(lifecycle(outcome.receipt()))
    }

    fn earlier_resume(
        &mut self,
        suspension_id: &str,
        operation: &soma::OperationId,
    ) -> Result<Option<soma_local::EarlierResume>, soma_local::SuspensionFailure> {
        self.runtime.earlier_resume(suspension_id, operation)
    }

    fn suspension_tenant(
        &mut self,
        suspension_id: &str,
    ) -> Result<String, soma_local::SuspensionFailure> {
        self.runtime.suspension_tenant(suspension_id)
    }

    fn suspension_holds(
        &mut self,
    ) -> Result<soma_local::InstanceHolds, soma_local::SuspensionFailure> {
        self.runtime.suspension_holds()
    }

    fn discard_suspension(
        &mut self,
        suspension_id: &str,
    ) -> Result<(), soma_local::SuspensionFailure> {
        self.runtime.destroy_suspension(suspension_id)
    }

    fn checkpoint(
        &mut self,
        instance: &soma::InstanceId,
        operation: &soma::OperationId,
        flush_millis: Option<u32>,
    ) -> Result<soma_local::CheckpointReceipt, soma_local::CheckpointFailure> {
        self.runtime
            .checkpoint_machine(instance, operation, flush_millis)
    }

    fn checkpoints(
        &mut self,
        instance: &soma::InstanceId,
    ) -> Result<Vec<soma_local::CheckpointReceipt>, soma_local::CheckpointFailure> {
        self.runtime.published_checkpoints(instance)
    }

    fn checkpoint_guest(&self, taken: &soma_local::CheckpointReceipt) -> soma::CheckpointGuest {
        self.runtime
            .checkpoint_guest(&taken.instance_id, &taken.checkpoint_id)
    }

    fn record_checkpoint_tenants(&self, owner: &dyn Fn(&soma::InstanceId) -> Option<String>) {
        self.runtime.record_checkpoint_tenants(owner);
    }

    fn checkpoint_tenant(
        &self,
        instance: &soma::InstanceId,
    ) -> Result<Option<String>, soma_local::CheckpointFailure> {
        self.runtime.checkpoint_tenant(instance)
    }

    fn tenant_storage(&self) -> Option<&dyn crate::TenantStorage> {
        Some(&self.runtime)
    }

    fn discard_checkpoint(
        &mut self,
        instance: &soma::InstanceId,
        checkpoint: &soma::OperationId,
        state_digest: &soma::GenerationId,
    ) -> Result<(), soma_local::CheckpointFailure> {
        self.runtime
            .discard_checkpoint(instance, checkpoint, state_digest)
    }

    fn finish_checkpoint_discards(
        &mut self,
        instance: &soma::InstanceId,
    ) -> Result<(), soma_local::CheckpointFailure> {
        self.runtime.finish_checkpoint_discards(instance)
    }

    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    fn open_checkpoint_export(
        &mut self,
        owner: &soma::MachineName,
        receipt: &soma_local::CheckpointReceipt,
    ) -> Result<soma_local::CheckpointExport, soma_local::CheckpointFailure> {
        self.runtime.open_checkpoint_export(owner, receipt)
    }

    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    fn commit_checkpoint_import(
        &mut self,
        owner: &soma::MachineName,
        receipt: &soma_local::CheckpointReceipt,
        stage: &soma_local::ImportStage,
        absent: bool,
    ) -> Result<(), soma_local::CheckpointFailure> {
        self.runtime
            .commit_checkpoint_import(owner, receipt, stage, absent)
    }

    fn unfinished_restore(
        &mut self,
        instance: &soma::InstanceId,
        volume: &[u8; 16],
    ) -> Result<bool, soma::ManagedFailure> {
        self.runtime.unfinished_restore(instance, volume)
    }

    /// The volume store lives in the host daemon, so this forwards to the control socket and
    /// reports the missing capability when no socket is configured.
    fn volume_binding(&mut self, instance: &str) -> Result<VolumeBinding, VolumeFailure> {
        self.volumes.binding(instance)
    }

    fn volume_owned(
        &mut self,
        instance: &str,
        limit: Option<std::time::Duration>,
    ) -> Result<Option<OwnedVolume>, VolumeFailure> {
        self.volumes.owned(instance, limit)
    }

    fn volume_gone(
        &mut self,
        volume: &str,
        limit: std::time::Duration,
    ) -> Result<bool, VolumeFailure> {
        self.volumes.gone(volume, limit)
    }

    fn volume(
        &mut self,
        operation: VolumeOperation,
        body: &VolumeBody,
    ) -> Result<VolumeReport, VolumeFailure> {
        if matches!(operation, VolumeOperation::Attach | VolumeOperation::Detach)
            && self.volumes.configured()
        {
            if let Some(report) = self.live_workspace(operation, body)? {
                return Ok(report);
            }
            if operation == VolumeOperation::Attach {
                self.leaves_no_restore_undone(body)?;
            }
        }
        self.volumes.call(operation, body)
    }

    fn attach_data_volume(
        &mut self,
        instance: &soma::InstanceId,
        request: &soma_hostd::DataVolumeStageRequest,
    ) -> Result<soma_local::ExtraVolumeSuccess, soma_local::ExtraVolumeFailure> {
        self.live_attach_data_volume(instance, request)
    }

    fn detach_data_volume(
        &mut self,
        instance: &soma::InstanceId,
        request: &soma_hostd::DataVolumeSlotRequest,
    ) -> Result<soma_local::ExtraVolumeSuccess, soma_local::ExtraVolumeFailure> {
        self.live_or_offline_detach_data_volume(instance, request)
    }

    fn destroy_data_volume(
        &mut self,
        request: &soma_hostd::DataVolumeDestroyRequest,
    ) -> Result<VolumeReport, VolumeFailure> {
        self.volumes.destroy_data_volume(request)
    }

    fn data_volumes_for_instance(
        &mut self,
        instance: &str,
    ) -> Result<Vec<soma_hostd::DataVolumeEntry>, VolumeFailure> {
        self.volumes.data_volumes_for_instance(instance)
    }
}
