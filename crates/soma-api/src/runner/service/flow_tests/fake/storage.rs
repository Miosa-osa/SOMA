//! What the flow double answers about records and checkpoints.

use std::sync::atomic::Ordering;

use soma::ManagedFailure;

use super::Fake;
use crate::facade::{SandboxFacade as _, SandboxStorage};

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
