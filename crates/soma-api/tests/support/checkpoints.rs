//! What the route double holds for the checkpoint routes: a store, and one launch record.

/// The published checkpoints and the recorded launch of the one sandbox the double serves.
#[derive(Default)]
pub struct CheckpointFake {
    /// What the host has published; a destroy leaves it, as a host that keeps checkpoints does.
    pub published: Vec<soma_local::CheckpointReceipt>,
    /// The shape and name the sandbox's durable record holds.
    pub recorded_shape: Option<soma::MachineShape>,
    pub recorded_name: Option<soma::MachineName>,
    /// Every restore that reached the engine, as it was asked.
    pub restored: Vec<soma::LaunchMachineRequest>,
    /// Every checkpoint a discard removed, in order.
    pub discarded: Vec<soma::OperationId>,
    /// An earlier discard retired a checkpoint and its files could not be removed, so no
    /// listing shows it.
    pub unfinished_discard: bool,
    /// How long each capture gave the guest to write its files.
    pub flushes: Vec<Option<u32>>,
    /// Why the host refuses a capture; `None` is a host with no checkpoint store.
    pub capture_refusal: Option<soma_local::CheckpointFailure>,
    /// A restore of the sandbox was cut off after it replaced its volume's disk.
    pub unfinished_restore: bool,
    /// What the host says to whether a volume is gone, when not by which one the sandbox owns.
    pub gone: Option<bool>,
    /// The durable volume a fork copies for its child, when its checkpoint has one.
    pub forked_volume: Option<String>,
    /// What the host daemon answers the next questions which volume an Instance owns with, before
    /// it answers as it otherwise does.
    pub owned_answers: std::collections::VecDeque<
        Result<Option<soma_api::volumes::OwnedVolume>, soma_api::volumes::VolumeFailure>,
    >,
    /// The tenant kept beside the checkpoints, which a reboot leaves.
    pub tenant: std::sync::Mutex<Option<String>>,
    /// Leaves the listing as the storage trait gives it, as a facade with no store does; whose
    /// checkpoints it keeps cannot be read then.
    pub unlisted: bool,
    /// The resume that spent the suspension, which the host remembers for its repeat.
    pub resumed: Option<(soma::OperationId, soma_local::EarlierResume)>,
}

/// A storage facade that overrides nothing.
pub struct Inherited;

impl soma_api::SandboxStorage for Inherited {}

impl CheckpointFake {
    /// Publishes one checkpoint of the fixture sandbox under `id`.
    pub fn publish(&mut self, id: &str) {
        let digest = |fill: &str| format!("sha256:{}", fill.repeat(64));
        self.published.push(soma_local::CheckpointReceipt {
            instance_id: soma::InstanceId::new(super::FIXTURE_INSTANCE_ID).expect("instance"),
            checkpoint_id: soma::OperationId::new(id).expect("checkpoint"),
            generation_id: soma::GenerationId::new(digest("1")).expect("generation"),
            state_digest: digest("2"),
            memory_digest: digest("3"),
            memory_bytes: 4096,
            overlay_bytes: 0,
            overlay_digest: None,
            volume: None,
        });
    }
}

impl soma_api::TenantStorage for CheckpointFake {
    fn capture_for(
        &self,
        tenant: &str,
        limits: soma_local::CheckpointLimits,
        instance: &soma::InstanceId,
        _operation: &soma::OperationId,
        _flush_millis: Option<u32>,
    ) -> Result<soma_local::CheckpointReceipt, soma_local::TenantCheckpointFailure> {
        let kept = self.published.len() as u64;
        if let Some(most) = limits.max_count.filter(|most| kept >= *most) {
            return Err(soma_local::TenantCheckpointFailure::TooMany(most));
        }
        *self.tenant.lock().expect("tenant") = Some(tenant.to_owned());
        let mut published = self.published.iter();
        published
            .find(|receipt| &receipt.instance_id == instance)
            .cloned()
            .ok_or_else(|| soma_local::CheckpointFailure::NotFound.into())
    }

    fn kept(
        &self,
        of: soma_local::CheckpointsOf<'_>,
    ) -> Result<Vec<soma_local::KeptCheckpoint>, soma_local::CheckpointFailure> {
        let tenant = self.tenant.lock().expect("tenant").clone();
        if let soma_local::CheckpointsOf::Tenant(asked) = of
            && tenant.as_deref() != Some(asked)
        {
            return Ok(Vec::new());
        }
        let kept = self
            .published
            .iter()
            .map(|receipt| soma_local::KeptCheckpoint {
                receipt: receipt.clone(),
                tenant: tenant.clone(),
                disk_bytes: 8_192,
                tenant_requested: true,
            });
        Ok(kept.collect())
    }
}
