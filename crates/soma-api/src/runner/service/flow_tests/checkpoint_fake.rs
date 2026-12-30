//! Fake pause/resume/inspect and checkpoint/fork/discard methods for `Engine`.

use std::sync::atomic::Ordering;

use soma::{
    BackendFailureKind, BackendKind, InspectMachineRequest, LaunchMachineRequest, ManagedFailure,
};

use crate::facade::{LifecycleOutcome, SandboxSnapshot};

use super::Engine;

/// A checkpoint is one sandbox's: two sandboxes may each hold one under the same id.
fn stored(instance: &soma::InstanceId, checkpoint: &soma::OperationId) -> String {
    format!("{}/{}", instance.as_str(), checkpoint.as_str())
}

impl Engine {
    /// Whether the next destroy finds its sandbox's turn held; each answer uses one of them up.
    pub(super) fn holds_destroy(&self) -> bool {
        self.destroys_held
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
            .is_ok()
    }

    /// Holds a launch, a restore or a fork before its machine is built, so a test can watch what
    /// the runner answers while one is still in flight.
    pub(super) fn hold_launch(&self) {
        let gate = self.launch_gate.lock().expect("gate").take();
        if let Some(gate) = gate {
            let _ = gate.recv();
        }
    }

    /// Ends a launch, a restore or a fork with the failure a test left for it.
    pub(super) fn refuse_launch(&self) -> Result<(), ManagedFailure> {
        let refusal = self.launch_refusal.lock().expect("refusal").take();
        refusal.map_or(Ok(()), Err)
    }

    pub(super) fn fake_inspect(
        &self,
        request: &InspectMachineRequest,
        receipt: soma::ExecutionReceipt,
    ) -> SandboxSnapshot {
        let paused = self
            .paused_instances
            .lock()
            .expect("paused")
            .contains(request.instance_id().as_str());
        SandboxSnapshot {
            instance_id: request.instance_id().clone(),
            state: if paused {
                soma::MachineState::Paused
            } else {
                soma::MachineState::Ready
            },
            backend: BackendKind::LinuxKvm,
            receipt,
            machine_lost: false,
            shut_down_by_guest: false,
        }
    }

    pub(super) fn fake_pause(
        &self,
        instance_id: &soma::InstanceId,
        pausing: bool,
    ) -> Result<(), soma_local::PauseFailure> {
        let given_up = self.given_up.lock().expect("given up");
        if !self.pause_enabled.load(Ordering::SeqCst) || given_up.contains(instance_id.as_str()) {
            return Err(soma_local::PauseFailure::Unavailable);
        }
        let mut paused = self.paused_instances.lock().expect("paused");
        if pausing {
            paused.insert(instance_id.as_str().to_owned());
        } else {
            paused.remove(instance_id.as_str());
        }
        Ok(())
    }

    pub(super) fn fake_checkpoint(
        &self,
        instance: &soma::InstanceId,
        operation: &soma::OperationId,
    ) -> Result<soma_local::CheckpointReceipt, soma_local::CheckpointFailure> {
        if !self.checkpoint_enabled.load(Ordering::SeqCst) {
            return Err(soma_local::CheckpointFailure::Unsupported);
        }
        if let Some(refusal) = self.checkpoint_refusal.lock().expect("refusal").take() {
            return Err(refusal);
        }
        let receipt = soma_local::CheckpointReceipt {
            instance_id: instance.clone(),
            checkpoint_id: operation.clone(),
            generation_id: soma::GenerationId::new(format!("sha256:{}", "11".repeat(32)))
                .expect("generation"),
            state_digest: format!("sha256:{}", "22".repeat(32)),
            memory_digest: format!("sha256:{}", "33".repeat(32)),
            memory_bytes: 512 * 1024 * 1024,
            overlay_bytes: 1024 * 1024,
            overlay_digest: Some(format!("sha256:{}", "44".repeat(32))),
            volume: None,
        };
        self.checkpoints
            .lock()
            .expect("checkpoints")
            .insert(stored(instance, operation), receipt.clone());
        Ok(receipt)
    }

    /// What the store holds for `instance`, as the host's listing reads it back.
    pub(super) fn fake_checkpoints(
        &self,
        instance: &soma::InstanceId,
    ) -> Vec<soma_local::CheckpointReceipt> {
        let published = self.checkpoints.lock().expect("checkpoints");
        let of_instance = published
            .values()
            .filter(|receipt| receipt.instance_id == *instance);
        of_instance.cloned().collect()
    }

    pub(super) fn fake_discard_checkpoint(
        &self,
        instance: &soma::InstanceId,
        checkpoint: &soma::OperationId,
        state_digest: &soma::GenerationId,
    ) -> Result<(), soma_local::CheckpointFailure> {
        if !self.checkpoint_enabled.load(Ordering::SeqCst) {
            return Err(soma_local::CheckpointFailure::Unsupported);
        }
        let mut guard = self.checkpoints.lock().expect("checkpoints");
        let Some(existing) = guard.get(&stored(instance, checkpoint)) else {
            return Err(soma_local::CheckpointFailure::NotFound);
        };
        if existing.state_digest != state_digest.as_str() {
            return Err(soma_local::CheckpointFailure::CaptureRefused);
        }
        guard.remove(&stored(instance, checkpoint));
        Ok(())
    }

    pub(super) fn fake_fork(
        &self,
        request: &LaunchMachineRequest,
        source: &soma::InstanceId,
        checkpoint: &soma::OperationId,
        mut outcome: LifecycleOutcome,
    ) -> Result<LifecycleOutcome, ManagedFailure> {
        if !self.checkpoint_enabled.load(Ordering::SeqCst) {
            return Err(ManagedFailure::Backend(BackendFailureKind::Unsupported));
        }
        let exists = self
            .checkpoints
            .lock()
            .expect("checkpoints")
            .contains_key(&stored(source, checkpoint));
        if !exists {
            return Err(ManagedFailure::State(
                soma::ManagedStateError::MachineNotFound,
            ));
        }
        self.hold_launch();
        self.forks.fetch_add(1, Ordering::SeqCst);
        self.forked.lock().expect("forked").push(request.clone());
        self.refuse_launch()?;
        outcome.instance_id = request.instance_id().clone();
        Ok(outcome)
    }
}
