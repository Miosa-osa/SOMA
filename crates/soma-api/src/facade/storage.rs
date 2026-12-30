//! What outlives a machine: the storage half of the facade the handlers drive.

use std::time::Duration;

use soma::{InstanceId, MachineName, ManagedFailure, OperationId};
use soma_local::{CheckpointFailure, CheckpointReceipt, SuspensionFailure};

use super::{
    LifecycleOutcome, OwnedVolume, VolumeBinding, VolumeBody, VolumeFailure, VolumeOperation,
    VolumeReport, outcomes::unsupported_suspension,
};

/// Checkpoint publication, sealed Suspensions and the host daemon's durable data volumes.
///
/// Every [`super::SandboxFacade`] is one of these. A backend with no host control socket keeps
/// the defaults, which report the missing capability rather than an invented answer.
pub trait SandboxStorage {
    /// The tenant owner records this facade's sandboxes and volumes are answered by.
    fn owners(&self) -> Option<&crate::owners::Owners> {
        None
    }

    /// Whether the end of a sandbox was begun and nobody is finishing it.
    ///
    /// # Errors
    ///
    /// Returns the facade's typed managed failure when that cannot be read.
    fn termination_interrupted(&mut self, _: &InstanceId) -> Result<bool, ManagedFailure> {
        Ok(false)
    }

    /// The recorded label under which a sandbox's checkpoints may be discarded.
    ///
    /// # Errors
    ///
    /// Returns a storage failure if ownership could not be verified.
    fn checkpoint_owner(&mut self, _: &InstanceId) -> Result<Option<MachineName>, ManagedFailure> {
        Ok(None)
    }

    /// Reads one running sandbox into a sealed Suspension and ends it (ADR 0034).
    ///
    /// # Errors
    ///
    /// Returns the typed suspension failure.
    fn suspend(
        &mut self,
        _request: &soma_local::SuspendRequest,
    ) -> Result<soma_local::Suspended, SuspensionFailure> {
        Err(unsupported_suspension())
    }

    /// Resumes a Suspension as a new sandbox, then destroys the Suspension.
    /// # Errors
    /// Returns the typed suspension failure; the Suspension is kept when nothing resumed.
    fn resume_suspension(
        &mut self,
        _request: &soma_local::ResumeRequest,
    ) -> Result<LifecycleOutcome, SuspensionFailure> {
        Err(unsupported_suspension())
    }

    /// What the resume `operation` of a Suspension came to, if the host remembers one.
    /// # Errors
    /// Returns the typed suspension failure when it cannot be read.
    fn earlier_resume(
        &mut self,
        _suspension_id: &str,
        _operation: &OperationId,
    ) -> Result<Option<soma_local::EarlierResume>, SuspensionFailure> {
        Ok(None)
    }

    /// The tenant a Suspension was sealed for.
    /// # Errors
    /// Returns the typed suspension failure; `Unknown` when none of that identity is held.
    fn suspension_tenant(&mut self, _suspension_id: &str) -> Result<String, SuspensionFailure> {
        Err(unsupported_suspension())
    }

    /// What the Suspensions of this facade still need of the prepared store, for a prune.
    /// # Errors
    /// Returns the typed suspension failure when they cannot be read.
    fn suspension_holds(&mut self) -> Result<soma_local::InstanceHolds, SuspensionFailure> {
        Ok(soma_local::InstanceHolds::default())
    }

    /// Discards a Suspension without resuming it.
    /// # Errors
    /// Returns the typed suspension failure.
    fn discard_suspension(&mut self, _suspension_id: &str) -> Result<(), SuspensionFailure> {
        Err(unsupported_suspension())
    }

    /// Captures a running sandbox for the supplied operation identity. With `_flush_millis` its
    /// guest first gets that long to write its files; [`Self::checkpoint_guest`] says if it did.
    ///
    /// # Errors
    ///
    /// Returns the ownership, capture, or publication failure.
    fn checkpoint(
        &mut self,
        _instance: &InstanceId,
        _operation: &OperationId,
        _flush_millis: Option<u32>,
    ) -> Result<CheckpointReceipt, CheckpointFailure> {
        Err(CheckpointFailure::Unsupported)
    }

    /// The receipt of every checkpoint a sandbox has published on this host.
    ///
    /// # Errors
    ///
    /// Returns `Unsupported` when this facade cannot list checkpoints, or the storage failure.
    fn checkpoints(
        &mut self,
        _instance: &InstanceId,
    ) -> Result<Vec<CheckpointReceipt>, CheckpointFailure> {
        Err(CheckpointFailure::Unsupported)
    }

    /// What a sandbox's guest did around a capture, as its host noted it.
    fn checkpoint_guest(&self, _: &soma_local::CheckpointReceipt) -> soma::CheckpointGuest {
        soma::CheckpointGuest::UNKNOWN
    }

    /// Keeps the tenant `owner` names for a sandbox beside each of its checkpoints that has none.
    fn record_checkpoint_tenants(&self, _owner: &dyn Fn(&InstanceId) -> Option<String>) {}

    /// The one tenant kept beside every checkpoint of a sandbox, which outlives a reboot.
    ///
    /// # Errors
    ///
    /// Returns the storage failure when the store cannot be read.
    fn checkpoint_tenant(&self, _: &InstanceId) -> Result<Option<String>, CheckpointFailure> {
        Ok(None)
    }

    /// This facade's checkpoints as their tenants hold them; `None` keeps no account of that.
    fn tenant_storage(&self) -> Option<&dyn crate::TenantStorage> {
        None
    }

    /// Discards an exact published checkpoint after its consumer is finished.
    /// # Errors
    /// Returns a refusal if the durable publication cannot be safely removed.
    fn discard_checkpoint(
        &mut self,
        _instance: &InstanceId,
        _checkpoint: &OperationId,
        _state_digest: &soma::GenerationId,
    ) -> Result<(), CheckpointFailure> {
        Err(CheckpointFailure::Unsupported)
    }

    /// Finishes every discard of a sandbox's checkpoints that stopped before its files were gone.
    /// # Errors
    /// Returns a refusal while a discarded checkpoint's files are still on the host.
    fn finish_checkpoint_discards(
        &mut self,
        _instance: &InstanceId,
    ) -> Result<(), CheckpointFailure> {
        Ok(())
    }

    /// Opens a published capture for an off-host backup, for its authorized owner (ADR 0064).
    ///
    /// # Errors
    ///
    /// Returns the owner, receipt, or storage refusal.
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    fn open_checkpoint_export(
        &mut self,
        _owner: &MachineName,
        _receipt: &CheckpointReceipt,
    ) -> Result<soma_local::CheckpointExport, CheckpointFailure> {
        Err(CheckpointFailure::Unsupported)
    }

    /// Verifies and publishes a capture received from off-host storage (ADR 0065, ADR 0066).
    ///
    /// # Errors
    ///
    /// Returns the import's refusal; the stage is kept for a retry or an abort.
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    fn commit_checkpoint_import(
        &mut self,
        _owner: &MachineName,
        _receipt: &CheckpointReceipt,
        _stage: &soma_local::ImportStage,
        _absent: bool,
    ) -> Result<(), CheckpointFailure> {
        Err(CheckpointFailure::Unsupported)
    }

    /// Performs one durable data volume operation through the host daemon (ADR 0053 Step A).
    ///
    /// # Errors
    ///
    /// Returns the missing capability, the daemon's stable refusal, or a transport failure.
    fn volume(
        &mut self,
        _operation: VolumeOperation,
        _body: &VolumeBody,
    ) -> Result<VolumeReport, VolumeFailure> {
        Err(VolumeFailure::Unconfigured)
    }

    /// Reads which volume one Instance owns, for a stop that must detach it.
    ///
    /// # Errors
    ///
    /// Returns the host daemon's refusal or transport failure.
    fn volume_owned(
        &mut self,
        _instance: &str,
        _limit: Option<Duration>,
    ) -> Result<Option<OwnedVolume>, VolumeFailure> {
        Ok(None)
    }

    /// Whether the host is sure that `volume` is not there and that it is not making it.
    ///
    /// # Errors
    ///
    /// Returns the typed volume failure when the host cannot say.
    fn volume_gone(&mut self, _volume: &str, _limit: Duration) -> Result<bool, VolumeFailure> {
        Ok(false)
    }

    /// Whether an unfinished restore of `instance` may have replaced the disk of `volume`.
    ///
    /// # Errors
    ///
    /// Returns the durable-store failure when the sandbox's record cannot be read.
    fn unfinished_restore(
        &mut self,
        _instance: &InstanceId,
        _volume: &[u8; 16],
    ) -> Result<bool, ManagedFailure> {
        Ok(false)
    }

    /// Opens the volume attached to one Instance, for the launch that binds a machine to it.
    ///
    /// # Errors
    ///
    /// Returns the typed volume failure the host daemon refused with.
    fn volume_binding(&mut self, _instance: &str) -> Result<VolumeBinding, VolumeFailure> {
        Err(VolumeFailure::Unconfigured)
    }

    /// Live-attaches one portable data volume (`VolumeKind::Data`, slots `0..4`).
    /// # Errors
    /// Returns [`soma_local::ExtraVolumeFailure`].
    fn attach_data_volume(
        &mut self,
        _instance: &InstanceId,
        _request: &soma_hostd::DataVolumeStageRequest,
    ) -> Result<soma_local::ExtraVolumeSuccess, soma_local::ExtraVolumeFailure> {
        Err(soma_local::ExtraVolumeFailure::Unconfigured)
    }

    /// Detaches one portable data volume (`VolumeKind::Data`), live or offline.
    /// # Errors
    /// Returns [`soma_local::ExtraVolumeFailure`].
    fn detach_data_volume(
        &mut self,
        _instance: &InstanceId,
        _request: &soma_hostd::DataVolumeSlotRequest,
    ) -> Result<soma_local::ExtraVolumeSuccess, soma_local::ExtraVolumeFailure> {
        Err(soma_local::ExtraVolumeFailure::Unconfigured)
    }

    /// Destroys one detached portable data volume owned by `tenant`.
    /// # Errors
    /// Returns [`VolumeFailure`].
    fn destroy_data_volume(
        &mut self,
        _request: &soma_hostd::DataVolumeDestroyRequest,
    ) -> Result<VolumeReport, VolumeFailure> {
        Err(VolumeFailure::Unconfigured)
    }

    /// Lists portable data volumes attached or staged on `instance`.
    /// # Errors
    /// Returns [`VolumeFailure`].
    fn data_volumes_for_instance(
        &mut self,
        _instance: &str,
    ) -> Result<Vec<soma_hostd::DataVolumeEntry>, VolumeFailure> {
        Ok(Vec::new())
    }
}
