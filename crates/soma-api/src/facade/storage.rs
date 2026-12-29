//! What outlives a machine: the storage half of the facade the handlers drive.

use super::{
    LifecycleOutcome, OwnedVolume, VolumeBinding, VolumeBody, VolumeFailure, VolumeOperation,
    VolumeReport, outcomes::unsupported_suspension,
};
use soma_local::SuspensionFailure;

/// Checkpoint publication, sealed Suspensions and the host daemon's durable data volumes.
///
/// Every [`super::SandboxFacade`] is one of these. A backend with no host control socket keeps
/// the defaults, which report the missing capability rather than an invented answer.
pub trait SandboxStorage {
    /// The tenant owner records this facade's sandboxes and volumes are answered by.
    ///
    /// The default keeps none, and every tenant is then answered alike.
    fn owners(&self) -> Option<&crate::owners::Owners> {
        None
    }

    /// Whether the end of `instance_id` was begun and nobody is finishing it.
    ///
    /// The default cannot tell, and so leaves the sandbox to whoever may be.
    ///
    /// # Errors
    ///
    /// Returns the facade's typed managed failure when that cannot be read.
    fn termination_interrupted(
        &mut self,
        _instance_id: &soma::InstanceId,
    ) -> Result<bool, soma::ManagedFailure> {
        Ok(false)
    }

    /// The recorded label under which a sandbox's checkpoints may be discarded, also of one that
    /// ended and that nothing can be restored over.
    ///
    /// The default knows none, and so lets nobody discard one it is asked about.
    ///
    /// # Errors
    ///
    /// Returns a storage failure if ownership could not be verified.
    fn checkpoint_owner(
        &mut self,
        _instance: &soma::InstanceId,
    ) -> Result<Option<soma::MachineName>, soma::ManagedFailure> {
        Ok(None)
    }

    /// Reads one running sandbox into a sealed Suspension and ends it (ADR 0034).
    ///
    /// The default refuses as unsupported, which leaves the sandbox running.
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
    ///
    /// # Errors
    ///
    /// Returns the typed suspension failure; the Suspension is kept when nothing resumed.
    fn resume_suspension(
        &mut self,
        _request: &soma_local::ResumeRequest,
    ) -> Result<LifecycleOutcome, SuspensionFailure> {
        Err(unsupported_suspension())
    }

    /// The tenant a Suspension was sealed for.
    ///
    /// # Errors
    ///
    /// Returns the typed suspension failure; `Unknown` when none of that identity is held.
    fn suspension_tenant(&mut self, _suspension_id: &str) -> Result<String, SuspensionFailure> {
        Err(unsupported_suspension())
    }

    /// What the Suspensions of this facade still need of the prepared store, for a prune.
    ///
    /// The default holds no Suspension, as its [`Self::suspend`] makes none. A facade that
    /// suspends must answer here, or a prune removes what its resumes launch from.
    ///
    /// # Errors
    ///
    /// Returns the typed suspension failure when they cannot be read.
    fn suspension_holds(&mut self) -> Result<soma_local::InstanceHolds, SuspensionFailure> {
        Ok(soma_local::InstanceHolds::default())
    }

    /// Discards a Suspension without resuming it.
    ///
    /// # Errors
    ///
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
        _instance: &soma::InstanceId,
        _operation: &soma::OperationId,
        _flush_millis: Option<u32>,
    ) -> Result<soma_local::CheckpointReceipt, soma_local::CheckpointFailure> {
        Err(soma_local::CheckpointFailure::Unsupported)
    }

    /// The receipt of every checkpoint a sandbox has published on this host.
    ///
    /// An empty list is a statement that the host holds none for this sandbox: the runner drops
    /// its record of every checkpoint a list lacks. A facade that captures checkpoints must
    /// therefore list them here. The default cannot list, and says so with `Unsupported`, which
    /// is never read as a sandbox with no checkpoints, by the runner or by a destroy.
    ///
    /// # Errors
    ///
    /// Returns `Unsupported` when this facade cannot list checkpoints, and the storage failure
    /// when the store cannot be read.
    fn checkpoints(
        &mut self,
        _instance: &soma::InstanceId,
    ) -> Result<Vec<soma_local::CheckpointReceipt>, soma_local::CheckpointFailure> {
        Err(soma_local::CheckpointFailure::Unsupported)
    }

    /// What a sandbox's guest did around a capture, as its host noted it.
    fn checkpoint_guest(&self, _: &soma_local::CheckpointReceipt) -> soma::CheckpointGuest {
        soma::CheckpointGuest::UNKNOWN
    }

    /// Keeps the tenant `owner` names for a sandbox beside each of its checkpoints that has none.
    fn record_checkpoint_tenants(&self, _owner: &dyn Fn(&soma::InstanceId) -> Option<String>) {}

    /// The one tenant kept beside every checkpoint of a sandbox, which outlives a reboot.
    ///
    /// # Errors
    ///
    /// Returns the storage failure when the store cannot be read.
    fn checkpoint_tenant(
        &self,
        _instance: &soma::InstanceId,
    ) -> Result<Option<String>, soma_local::CheckpointFailure> {
        Ok(None)
    }

    /// This facade's checkpoints as their tenants hold them; `None` keeps no account of that.
    fn tenant_storage(&self) -> Option<&dyn crate::TenantStorage> {
        None
    }

    /// Discards an exact published checkpoint after its consumer is finished.
    ///
    /// # Errors
    ///
    /// Returns a refusal if the durable publication cannot be safely removed.
    fn discard_checkpoint(
        &mut self,
        _instance: &soma::InstanceId,
        _checkpoint: &soma::OperationId,
        _state_digest: &soma::GenerationId,
    ) -> Result<(), soma_local::CheckpointFailure> {
        Err(soma_local::CheckpointFailure::Unsupported)
    }

    /// Finishes every discard of a sandbox's checkpoints that stopped before its files were gone.
    ///
    /// The default has no checkpoint store, so it has nothing to finish.
    ///
    /// # Errors
    ///
    /// Returns a refusal while a discarded checkpoint's files are still on the host.
    fn finish_checkpoint_discards(
        &mut self,
        _instance: &soma::InstanceId,
    ) -> Result<(), soma_local::CheckpointFailure> {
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
        _owner: &soma::MachineName,
        _receipt: &soma_local::CheckpointReceipt,
    ) -> Result<soma_local::CheckpointExport, soma_local::CheckpointFailure> {
        Err(soma_local::CheckpointFailure::Unsupported)
    }

    /// Verifies and publishes a capture received from off-host storage (ADR 0065, ADR 0066).
    ///
    /// # Errors
    ///
    /// Returns the import's refusal; the stage is kept for a retry or an abort.
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    fn commit_checkpoint_import(
        &mut self,
        _owner: &soma::MachineName,
        _receipt: &soma_local::CheckpointReceipt,
        _stage: &soma_local::ImportStage,
        _absent: bool,
    ) -> Result<(), soma_local::CheckpointFailure> {
        Err(soma_local::CheckpointFailure::Unsupported)
    }

    /// Performs one durable data volume operation through the host daemon.
    ///
    /// The volume store lives inside `soma-hostd` (ADR 0053 Step A), so a backend with no host
    /// control socket configured reports the missing capability rather than an invented answer.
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
    /// The default answers that this host serves no volumes, which is what a service with no
    /// host control socket has to say rather than a refusal.
    /// A caller that can do without the answer sets a `limit` on the wait for the daemon.
    ///
    /// # Errors
    ///
    /// Returns the host daemon's refusal, or the transport failure a wait that ran out is.
    fn volume_owned(
        &mut self,
        _instance: &str,
        _limit: Option<std::time::Duration>,
    ) -> Result<Option<OwnedVolume>, VolumeFailure> {
        Ok(None)
    }

    /// Whether the host is sure that `volume` is not there and that it is not making it.
    ///
    /// The default is not sure, so a caller keeps what it knows of the volume. `limit` is how long
    /// the host may take to say what it knows of the volume.
    ///
    /// # Errors
    ///
    /// Returns the typed volume failure when the host cannot say: it is copying or deleting the
    /// volume, its volume root is not mounted, or it did not answer.
    fn volume_gone(
        &mut self,
        _volume: &str,
        _limit: std::time::Duration,
    ) -> Result<bool, VolumeFailure> {
        Ok(false)
    }

    /// Whether an unfinished restore of `instance` may have replaced the disk of `volume`, asked
    /// before the volume is opened: opening it makes that restore impossible to undo.
    ///
    /// The default knows of none, as a facade that restores nothing does.
    ///
    /// # Errors
    ///
    /// Returns the durable-store failure when the sandbox's record cannot be read.
    fn unfinished_restore(
        &mut self,
        _instance: &soma::InstanceId,
        _volume: &[u8; 16],
    ) -> Result<bool, soma::ManagedFailure> {
        Ok(false)
    }

    /// Opens the volume attached to one Instance, for the launch that binds a machine to it.
    ///
    /// The default reports the missing capability, because a service with no host control socket
    /// serves no volume and a launch that needs one must be refused rather than served without.
    ///
    /// # Errors
    ///
    /// Returns the typed volume failure the host daemon refused with.
    fn volume_binding(&mut self, _instance: &str) -> Result<VolumeBinding, VolumeFailure> {
        Err(VolumeFailure::Unconfigured)
    }
}
