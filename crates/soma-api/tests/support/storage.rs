//! What the route tests' facade keeps beside its sandboxes: owners, checkpoints, suspensions and
//! volumes.
//!
//! It is apart from the facade's sandbox calls so each file stays inside the source budget.

use super::*;
use soma_api::volumes::{VolumeBody, VolumeFailure, VolumeOperation, VolumeReport};

/// What a suspension does before it answers, and how it fails after the sandbox ended, if it does.
pub type Suspends = Box<dyn FnOnce() -> Result<(), soma_local::SuspensionFailure> + Send>;

impl SandboxStorage for FakeFacade {
    fn owners(&self) -> Option<&soma_api::owners::Owners> {
        Some(&self.owners)
    }

    fn checkpoint(
        &mut self,
        _instance: &soma::InstanceId,
        operation: &soma::OperationId,
        flush_millis: Option<u32>,
    ) -> Result<soma_local::CheckpointReceipt, soma_local::CheckpointFailure> {
        self.checkpoints.flushes.push(flush_millis);
        let published = &self.checkpoints.published;
        let known = published
            .iter()
            .find(|receipt| &receipt.checkpoint_id == operation);
        let refusal = self.checkpoints.capture_refusal;
        known
            .cloned()
            .ok_or(refusal.unwrap_or(soma_local::CheckpointFailure::Unsupported))
    }

    fn checkpoint_guest(&self, _: &soma_local::CheckpointReceipt) -> soma::CheckpointGuest {
        soma::CheckpointGuest {
            programs: soma::CheckpointPrograms::Frozen,
            stopped_ms: Some(41),
            flush: soma::CheckpointFlush::Written,
        }
    }

    fn checkpoints(
        &mut self,
        instance: &soma::InstanceId,
    ) -> Result<Vec<soma_local::CheckpointReceipt>, soma_local::CheckpointFailure> {
        if self.checkpoints.unlisted {
            return checkpoints::Inherited.checkpoints(instance);
        }
        let mut published = self.checkpoints.published.clone();
        for receipt in &mut published {
            receipt.volume = self.checkpoints.forked_volume.as_ref().map(|_| {
                soma_local::CheckpointVolumeReceipt {
                    bytes: 1 << 30,
                    digest: format!("sha256:{}", "4".repeat(64)),
                    volume_id: Some("5".repeat(32)),
                }
            });
        }
        Ok(published)
    }

    fn record_checkpoint_tenants(&self, owner: &dyn Fn(&soma::InstanceId) -> Option<String>) {
        if let Some(receipt) = self.checkpoints.published.first() {
            let mut tenant = self.checkpoints.tenant.lock().expect("tenant");
            *tenant = tenant.take().or_else(|| owner(&receipt.instance_id));
        }
    }

    fn checkpoint_tenant(
        &self,
        _instance: &soma::InstanceId,
    ) -> Result<Option<String>, soma_local::CheckpointFailure> {
        if self.checkpoints.unlisted {
            return Err(soma_local::CheckpointFailure::Storage);
        }
        Ok(self.checkpoints.tenant.lock().expect("tenant").clone())
    }

    fn tenant_storage(&self) -> Option<&dyn soma_api::TenantStorage> {
        (!self.checkpoints.unlisted).then_some(&self.checkpoints)
    }

    fn discard_checkpoint(
        &mut self,
        _instance: &soma::InstanceId,
        checkpoint: &soma::OperationId,
        _state_digest: &soma::GenerationId,
    ) -> Result<(), soma_local::CheckpointFailure> {
        self.checkpoints
            .published
            .retain(|receipt| &receipt.checkpoint_id != checkpoint);
        self.checkpoints.discarded.push(checkpoint.clone());
        Ok(())
    }

    fn finish_checkpoint_discards(
        &mut self,
        _instance: &soma::InstanceId,
    ) -> Result<(), soma_local::CheckpointFailure> {
        if self.checkpoints.unfinished_discard {
            return Err(soma_local::CheckpointFailure::Storage);
        }
        Ok(())
    }

    /// A suspension waits for its sandbox as a stop does, and gives up the same way.
    fn suspend(
        &mut self,
        _request: &soma_local::SuspendRequest,
    ) -> Result<soma_local::Suspended, soma_local::SuspensionFailure> {
        if let Some(ends) = self.suspends.take() {
            let ended = ends();
            // A sandbox another caller holds does not answer a resize either.
            if let Err(soma_local::SuspensionFailure::Managed(ManagedFailure::StateStore(
                soma::StateStoreFailureKind::Conflict,
            ))) = &ended
            {
                self.resize_outcome = None;
            }
            ended?;
            return Ok(soma_local::Suspended {
                suspension_id: "ab".repeat(16),
                expires_unix: 1,
                sealed_bytes: 1,
                writes_lost: true,
                receipt: receipt(),
            });
        }
        let failure = match self.mode {
            Mode::TurnBusy => ManagedFailure::StateStore(soma::StateStoreFailureKind::Conflict),
            _ => ManagedFailure::Backend(BackendFailureKind::Unsupported),
        };
        Err(soma_local::SuspensionFailure::Managed(failure))
    }

    fn suspension_tenant(
        &mut self,
        _suspension_id: &str,
    ) -> Result<String, soma_local::SuspensionFailure> {
        self.suspended_for
            .map(str::to_owned)
            .ok_or(soma_local::SuspensionFailure::Unknown)
    }

    fn resume_suspension(
        &mut self,
        request: &soma_local::ResumeRequest,
    ) -> Result<LifecycleOutcome, soma_local::SuspensionFailure> {
        let tenant = self.suspended_for.take().unwrap_or_default().to_owned();
        self.checkpoints.resumed = Some((
            request.operation_id.clone(),
            soma_local::EarlierResume {
                instance_id: request.instance_id.clone(),
                tenant,
                receipt: Some(receipt()),
            },
        ));
        Ok(LifecycleOutcome {
            instance_id: request.instance_id.clone(),
            receipt: receipt(),
        })
    }

    fn earlier_resume(
        &mut self,
        _suspension_id: &str,
        operation: &soma::OperationId,
    ) -> Result<Option<soma_local::EarlierResume>, soma_local::SuspensionFailure> {
        let resumed = self.checkpoints.resumed.clone();
        Ok(resumed.and_then(|(made, earlier)| (&made == operation).then_some(earlier)))
    }

    fn suspension_holds(
        &mut self,
    ) -> Result<soma_local::InstanceHolds, soma_local::SuspensionFailure> {
        Err(soma_local::SuspensionFailure::Unknown)
    }

    fn discard_suspension(
        &mut self,
        _suspension_id: &str,
    ) -> Result<(), soma_local::SuspensionFailure> {
        self.suspended_for = None;
        Ok(())
    }

    fn unfinished_restore(
        &mut self,
        _instance: &soma::InstanceId,
        _volume: &[u8; 16],
    ) -> Result<bool, ManagedFailure> {
        Ok(self.checkpoints.unfinished_restore)
    }

    fn volume_binding(
        &mut self,
        instance: &str,
    ) -> Result<soma_api::volumes::VolumeBinding, soma_api::volumes::VolumeFailure> {
        self.volume_calls.push(instance.to_owned());
        self.binding
            .clone()
            .ok_or(soma_api::volumes::VolumeFailure::Refused(14))
    }

    fn volume_owned(
        &mut self,
        instance: &str,
        limit: Option<std::time::Duration>,
    ) -> Result<Option<soma_api::volumes::OwnedVolume>, soma_api::volumes::VolumeFailure> {
        if let Some(answer) = self.checkpoints.owned_answers.pop_front() {
            return answer;
        }
        if let Some(daemon) = &self.volume_daemon {
            return daemon.owned(instance, limit);
        }
        Ok(self.owned.clone())
    }

    fn volume_gone(
        &mut self,
        volume: &str,
        _limit: std::time::Duration,
    ) -> Result<bool, VolumeFailure> {
        if let Some(gone) = self.checkpoints.gone {
            return Ok(gone);
        }
        match self.volume_owned(volume, None)? {
            Some(owned) => Ok(owned.volume != volume),
            None => Ok(true),
        }
    }

    fn volume(
        &mut self,
        operation: VolumeOperation,
        body: &VolumeBody,
    ) -> Result<VolumeReport, VolumeFailure> {
        self.volume_operations.push(operation.name());
        if let Some(meanwhile) = self.volume_meanwhile.take()
            && let Some(refusal) = meanwhile()
        {
            return Err(VolumeFailure::Refused(refusal as u16));
        }
        let named = (body.volume_id.clone(), body.instance_id.clone());
        match operation {
            VolumeOperation::Attach => self.volume_bound = Some(named),
            VolumeOperation::Destroy => match &self.volume_bound {
                // The daemon's `VolumeInstanceMismatch`: the volume belongs to another Instance.
                Some(bound) if bound.0 == named.0 && bound.1 != named.1 => {
                    return Err(VolumeFailure::Refused(20));
                }
                _ => self.volume_bound = None,
            },
            // Read after an attach that bound nothing.
            VolumeOperation::Read
                if self.volume_bound.is_none()
                    && self
                        .volume_operations
                        .contains(&VolumeOperation::Attach.name()) =>
            {
                let missing = soma_hostd::FailureCode::VolumeMissing as u16;
                return Err(VolumeFailure::Refused(missing));
            }
            _ => {}
        }
        Ok(VolumeReport {
            volume_id: self
                .owned
                .as_ref()
                .map_or_else(String::new, |owned| owned.volume.clone()),
            operation: operation.name(),
            device: "vdc",
            state: "detached",
            ready: true,
            fsck: None,
            size_class_gib: (operation == VolumeOperation::Read).then_some(40),
            kind: None,
            slot: None,
            mount_point: None,
            read_only: None,
            size_bytes: None,
        })
    }
}
