//! What the flow double answers about records and checkpoints.

use std::sync::atomic::Ordering;

use soma::ManagedFailure;

use super::Fake;
use crate::facade::{SandboxFacade as _, SandboxStorage};

/// What each checkpoint of the double takes on its disk.
const DISK_BYTES: u64 = 4_096;

/// A storage facade that overrides nothing.
struct Inherited;

impl SandboxStorage for Inherited {}

impl SandboxStorage for Fake {
    fn checkpoint_owner(
        &mut self,
        instance: &soma::InstanceId,
    ) -> Result<Option<soma::MachineName>, ManagedFailure> {
        let suspended = self.0.suspended.lock().expect("suspended");
        let named = suspended
            .iter()
            .find(|entry| entry.instance_id() == instance)
            .and_then(|entry| entry.name().cloned());
        drop(suspended);
        named.map_or_else(|| self.restore_owner(instance), |name| Ok(Some(name)))
    }

    fn termination_interrupted(&mut self, _: &soma::InstanceId) -> Result<bool, ManagedFailure> {
        Ok(!self.0.ending_elsewhere.load(Ordering::SeqCst))
    }

    fn checkpoint(
        &mut self,
        instance: &soma::InstanceId,
        operation: &soma::OperationId,
    ) -> Result<soma_local::CheckpointReceipt, soma_local::CheckpointFailure> {
        self.ask_host();
        self.0.fake_checkpoint(instance, operation)
    }

    fn checkpoints(
        &mut self,
        instance: &soma::InstanceId,
    ) -> Result<Vec<soma_local::CheckpointReceipt>, soma_local::CheckpointFailure> {
        if self.0.checkpoints_unlisted.load(Ordering::SeqCst) {
            // The trait's own body, as an implementor that does not override it inherits it.
            return Inherited.checkpoints(instance);
        }
        Ok(self.0.fake_checkpoints(instance))
    }

    fn record_checkpoint_tenants(&self, owner: &dyn Fn(&soma::InstanceId) -> Option<String>) {
        let held = self.0.checkpoints.lock().expect("checkpoints");
        let mut tenants = self.0.checkpoint_tenants.lock().expect("tenants");
        for receipt in held.values() {
            if let Some(tenant) = owner(&receipt.instance_id) {
                tenants.entry(receipt.instance_id.clone()).or_insert(tenant);
            }
        }
    }

    fn checkpoint_tenant(
        &self,
        instance: &soma::InstanceId,
    ) -> Result<Option<String>, soma_local::CheckpointFailure> {
        let tenants = self.0.checkpoint_tenants.lock().expect("tenants");
        Ok(tenants.get(instance).cloned())
    }

    fn tenant_storage(&self) -> Option<&dyn crate::TenantStorage> {
        Some(self)
    }

    fn discard_checkpoint(
        &mut self,
        instance: &soma::InstanceId,
        checkpoint: &soma::OperationId,
        state_digest: &soma::GenerationId,
    ) -> Result<(), soma_local::CheckpointFailure> {
        self.0
            .fake_discard_checkpoint(instance, checkpoint, state_digest)
    }
}

/// Every checkpoint of the double was asked for by its tenant.
impl crate::TenantStorage for Fake {
    fn capture_for(
        &self,
        _tenant: &str,
        limits: soma_local::CheckpointLimits,
        instance: &soma::InstanceId,
        operation: &soma::OperationId,
    ) -> Result<soma_local::CheckpointReceipt, soma_local::TenantCheckpointFailure> {
        self.ask_host();
        let kept = self.0.checkpoints.lock().expect("checkpoints").len() as u64;
        if let Some(most) = limits.max_count.filter(|most| kept >= *most) {
            return Err(soma_local::TenantCheckpointFailure::TooMany(most));
        }
        if let Some(most) = limits
            .max_bytes
            .filter(|most| (kept + 1) * DISK_BYTES > *most)
        {
            return Err(soma_local::TenantCheckpointFailure::TooLarge(most));
        }
        Ok(self.0.fake_checkpoint(instance, operation)?)
    }

    fn kept(
        &self,
        of: soma_local::CheckpointsOf<'_>,
    ) -> Result<Vec<soma_local::KeptCheckpoint>, soma_local::CheckpointFailure> {
        let tenants = self.0.checkpoint_tenants.lock().expect("tenants");
        let held = self.0.checkpoints.lock().expect("checkpoints");
        let kept = held.values().map(|receipt| soma_local::KeptCheckpoint {
            tenant: tenants.get(&receipt.instance_id).cloned(),
            receipt: receipt.clone(),
            disk_bytes: DISK_BYTES,
            tenant_requested: true,
        });
        Ok(kept
            .filter(|kept| match of {
                soma_local::CheckpointsOf::Everyone => true,
                soma_local::CheckpointsOf::Tenant(tenant) => kept.tenant.as_deref() == Some(tenant),
                soma_local::CheckpointsOf::Instance(of) => &kept.receipt.instance_id == of,
            })
            .collect())
    }
}
