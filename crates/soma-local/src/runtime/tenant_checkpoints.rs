//! What a tenant keeps on this host, and a capture held to the limits its plan sets on that.

use super::LocalRuntime;

impl LocalRuntime {
    /// Captures a machine because its tenant asked for it.
    ///
    /// The checkpoint counts against `limits`, which [`Self::checkpoint_machine`], for the
    /// platform's own captures, knows nothing of. One that turns out larger than what is left is
    /// removed again before this answers.
    ///
    /// # Errors
    ///
    /// Returns which limit is reached, or the failure of the capture.
    pub fn checkpoint_for_tenant(
        &self,
        instance: &soma::InstanceId,
        operation: &soma::OperationId,
        tenant: &str,
        limits: crate::CheckpointLimits,
    ) -> Result<crate::CheckpointReceipt, crate::TenantCheckpointFailure> {
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        {
            if self.host_directory.is_none() {
                return Err(crate::CheckpointFailure::Unsupported.into());
            }
            let published = crate::backend::admit_requested(instance, operation, tenant, limits)?;
            let receipt = self.checkpoint_machine(instance, operation)?;
            let settled = crate::backend::settle_requested(instance, operation, tenant, limits);
            // One that was there before this request is not this request's to remove.
            if settled.is_err() && !published {
                self.take_back(&receipt);
            }
            settled.map(|()| receipt)
        }
        #[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
        {
            let _ = (self, instance, operation, tenant, limits);
            Err(crate::CheckpointFailure::Unsupported.into())
        }
    }

    /// Removes a checkpoint its caller is about to be refused.
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    fn take_back(&self, receipt: &crate::CheckpointReceipt) {
        let removed = soma::GenerationId::new(receipt.state_digest.clone())
            .map_err(|_| crate::CheckpointFailure::Storage)
            .and_then(|digest| {
                self.discard_checkpoint(&receipt.instance_id, &receipt.checkpoint_id, &digest)
            });
        if let Err(failure) = removed {
            let instance = receipt.instance_id.as_str();
            eprintln!("soma: a refused checkpoint of {instance} is still kept: {failure:?}");
        }
    }

    /// Lists published checkpoints of this host with the disk space each takes.
    ///
    /// A host with no checkpoint store keeps none, and answers an empty list.
    ///
    /// # Errors
    ///
    /// Returns the storage failure when the store cannot be read.
    pub fn kept_checkpoints(
        &self,
        of: crate::CheckpointsOf<'_>,
    ) -> Result<Vec<crate::KeptCheckpoint>, crate::CheckpointFailure> {
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        {
            if self.host_directory.is_none() {
                return Ok(Vec::new());
            }
            crate::backend::kept_checkpoints(of)
        }
        #[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
        {
            let _ = (self, of);
            Ok(Vec::new())
        }
    }

    /// The disk space a sandbox holds for its own writes, in allocated bytes.
    ///
    /// That is its private disk and its scratch volume, less the blocks they share with the image
    /// or with a checkpoint. A durable volume is not part of it. `host_pid` is the process that
    /// holds the machine, as a [`crate::ResizeOutcome`] names it. `None` when it cannot be read.
    #[must_use]
    pub fn held_disk(&self, instance: &soma::InstanceId, host_pid: u32) -> Option<u64> {
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        {
            self.host_directory.as_ref()?;
            crate::backend::held_disk(instance, host_pid)
        }
        #[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
        {
            let _ = (self, instance, host_pid);
            None
        }
    }
}
