//! Reading back what an Instance has published, and finishing what it retired, for a caller
//! reconciling its own records.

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
