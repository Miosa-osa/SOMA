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

    /// Whether `instance` currently has at least one published checkpoint on this host.
    ///
    /// # Errors
    ///
    /// Answers the store as unavailable when the checkpoints could not be listed. A destroy
    /// decides by this whether to keep the Instance's record, so a listing that failed is never
    /// read as an Instance with no checkpoints.
    pub(super) fn has_published_checkpoints(
        &self,
        instance: &soma::InstanceId,
    ) -> Result<bool, soma::ManagedFailure> {
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        {
            if self.host_directory.is_none() {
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
        {
            let _ = (self, instance);
            Ok(false)
        }
    }

    /// Discards every checkpoint a destroyed Instance published, naming each one that stays.
    pub(super) fn discard_checkpoints_of(&self, instance: &soma::InstanceId) {
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        {
            match crate::backend::published_checkpoints(instance) {
                Ok(published) => {
                    for (checkpoint, digest) in published {
                        if let Err(failure) =
                            self.discard_checkpoint(instance, &checkpoint, &digest)
                        {
                            eprintln!(
                                "soma: checkpoint {} of destroyed {} was not discarded: {failure:?}",
                                checkpoint.as_str(),
                                instance.as_str()
                            );
                        }
                    }
                }
                Err(failure) => eprintln!(
                    "soma: checkpoints of destroyed {} were not listed: {failure:?}",
                    instance.as_str()
                ),
            }
            if let Err(failure) = self.finish_checkpoint_discards(instance) {
                eprintln!(
                    "soma: a discarded checkpoint of destroyed {} was not removed: {failure:?}",
                    instance.as_str()
                );
            }
        }
        #[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
        {
            let _ = (self, instance);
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
