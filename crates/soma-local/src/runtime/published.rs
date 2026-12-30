//! Reading back what an Instance has published, and finishing what it retired, for a caller
//! reconciling its own records and for a destroy deciding what to keep.

use super::LocalRuntime;

impl LocalRuntime {
    /// Lists the receipt of every checkpoint `instance` has published on this host.
    ///
    /// A host with no checkpoint store has published none, and answers an empty list.
    ///
    /// # Errors
    ///
    /// Returns the storage failure when the store cannot be read.
    pub fn published_checkpoints(
        &self,
        instance: &soma::InstanceId,
    ) -> Result<Vec<crate::CheckpointReceipt>, crate::CheckpointFailure> {
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        {
            if self.host_directory.is_none() {
                return Ok(Vec::new());
            }
            crate::backend::published_receipts(instance)
        }
        #[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
        {
            let _ = (self, instance);
            Ok(Vec::new())
        }
    }

    /// What the guest did around the capture of `checkpoint`, as noted beside it on this host.
    #[must_use]
    pub fn checkpoint_guest(
        &self,
        instance: &soma::InstanceId,
        checkpoint: &soma::OperationId,
    ) -> soma::CheckpointGuest {
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        if self.host_directory.is_some() {
            return crate::backend::guest_of(instance, checkpoint);
        }
        let _ = (self, instance, checkpoint);
        soma::CheckpointGuest::UNKNOWN
    }

    /// Records beside every kept checkpoint that has no tenant the one `owner` names for its
    /// Instance, so that it is known after a reboot has cleared the state root.
    pub fn record_checkpoint_tenants(&self, owner: &dyn Fn(&soma::InstanceId) -> Option<String>) {
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        if self.host_directory.is_some() {
            crate::backend::record_tenants(owner);
        }
        #[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
        let _ = (self, owner);
    }

    /// The one tenant recorded beside every checkpoint this host keeps of `instance`, if any.
    ///
    /// # Errors
    ///
    /// Returns the storage failure when the store cannot be read.
    pub fn checkpoint_tenant(
        &self,
        instance: &soma::InstanceId,
    ) -> Result<Option<String>, crate::CheckpointFailure> {
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        {
            if self.host_directory.is_none() {
                return Ok(None);
            }
            crate::backend::tenant_of(instance)
        }
        #[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
        {
            let _ = (self, instance);
            Ok(None)
        }
    }

    /// Finishes every discard of `instance` that retired its publication and did not remove it.
    ///
    /// No listing shows a retired publication, so a caller that must know an Instance left
    /// nothing asks this before it says so. A host with no checkpoint store has nothing to finish.
    ///
    /// # Errors
    ///
    /// Returns the storage failure when a retired publication cannot be removed, and
    /// `Unconfirmed` when the Instance is being restored.
    pub fn finish_checkpoint_discards(
        &self,
        instance: &soma::InstanceId,
    ) -> Result<(), crate::CheckpointFailure> {
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        {
            let Some(state_root) = self
                .host_directory
                .as_deref()
                .and_then(std::path::Path::parent)
            else {
                return Ok(());
            };
            let _lease = crate::file_store::restore_lease(state_root, instance)
                .map_err(|_| crate::CheckpointFailure::Unconfirmed)?;
            crate::backend::finish_discards(instance)
        }
        #[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
        {
            let _ = (self, instance);
            Ok(())
        }
    }
}

/// Whether `instance` currently has at least one published checkpoint on this host, where
/// `hosted` says that the runtime has hosted Machines at all.
///
/// # Errors
///
/// Answers the store as unavailable when the checkpoints could not be listed. A destroy decides
/// by this whether to keep the Instance's record, so a listing that failed is never read as an
/// Instance with no checkpoints.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub(super) fn has_published_checkpoints(
    hosted: bool,
    instance: &soma::InstanceId,
) -> Result<bool, soma::ManagedFailure> {
    if !hosted {
        return Ok(false);
    }
    crate::backend::has_published(instance).map_err(|failure| {
        eprintln!(
            "soma: checkpoints of {} could not be listed: {failure:?}",
            instance.as_str()
        );
        soma::ManagedFailure::StateStore(soma::StateStoreFailureKind::Unavailable)
    })
}

#[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
#[allow(
    clippy::unnecessary_wraps,
    reason = "the KVM host's listing of the same name can fail"
)]
pub(super) fn has_published_checkpoints(
    _hosted: bool,
    _instance: &soma::InstanceId,
) -> Result<bool, soma::ManagedFailure> {
    Ok(false)
}
