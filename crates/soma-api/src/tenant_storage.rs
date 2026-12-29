//! The checkpoints a host keeps, as their tenants hold them: what each takes on the disk, and a
//! capture held to a tenant's limits (ADR 0119).

use soma::{InstanceId, OperationId};
use soma_local::{
    CheckpointFailure, CheckpointLimits, CheckpointReceipt, CheckpointsOf, KeptCheckpoint,
    LocalRuntime, TenantCheckpointFailure,
};

use crate::facade::SandboxFacade;

/// What a facade answers about its checkpoints beyond their receipts.
pub trait TenantStorage {
    /// Captures a sandbox because its tenant asked for it, which counts against `limits`.
    ///
    /// `flush_millis` is how long the guest may take to write its files first.
    ///
    /// # Errors
    ///
    /// Returns the limit that is reached, or the failure of the capture.
    fn capture_for(
        &self,
        tenant: &str,
        limits: CheckpointLimits,
        instance: &InstanceId,
        operation: &OperationId,
        flush_millis: Option<u32>,
    ) -> Result<CheckpointReceipt, TenantCheckpointFailure>;

    /// Lists checkpoints of this host with the disk space each takes.
    ///
    /// # Errors
    ///
    /// Returns the storage failure when the store cannot be read.
    fn kept(&self, of: CheckpointsOf<'_>) -> Result<Vec<KeptCheckpoint>, CheckpointFailure>;

    /// The disk space a sandbox holds for its own writes, given the process that holds its
    /// machine; `None` when it cannot be read.
    fn held_disk(&self, _instance: &InstanceId, _host_pid: u32) -> Option<u64> {
        None
    }
}

impl TenantStorage for LocalRuntime {
    fn capture_for(
        &self,
        tenant: &str,
        limits: CheckpointLimits,
        instance: &InstanceId,
        operation: &OperationId,
        flush_millis: Option<u32>,
    ) -> Result<CheckpointReceipt, TenantCheckpointFailure> {
        self.checkpoint_for_tenant(instance, operation, tenant, limits, flush_millis)
    }

    fn kept(&self, of: CheckpointsOf<'_>) -> Result<Vec<KeptCheckpoint>, CheckpointFailure> {
        self.kept_checkpoints(of)
    }

    fn held_disk(&self, instance: &InstanceId, host_pid: u32) -> Option<u64> {
        Self::held_disk(self, instance, host_pid)
    }
}

/// Captures a sandbox because `tenant` asked for it.
///
/// A facade that keeps no account of its tenants' checkpoints captures as it always did, unless a
/// limit was sent: that one it refuses, because it cannot hold the tenant to it.
pub(crate) fn capture_for<F: SandboxFacade + ?Sized>(
    facade: &mut F,
    tenant: &str,
    limits: CheckpointLimits,
    instance: &InstanceId,
    operation: &OperationId,
    flush_millis: Option<u32>,
) -> Result<CheckpointReceipt, TenantCheckpointFailure> {
    if let Some(checkpoints) = facade.tenant_storage() {
        return checkpoints.capture_for(tenant, limits, instance, operation, flush_millis);
    }
    if limits != CheckpointLimits::default() {
        return Err(CheckpointFailure::Unsupported.into());
    }
    Ok(facade.checkpoint(instance, operation, flush_millis)?)
}

/// Lists checkpoints of the facade's host, which one that keeps no account of them cannot.
pub(crate) fn kept<F: SandboxFacade + ?Sized>(
    facade: &F,
    of: CheckpointsOf<'_>,
) -> Result<Vec<KeptCheckpoint>, CheckpointFailure> {
    facade
        .tenant_storage()
        .ok_or(CheckpointFailure::Unsupported)?
        .kept(of)
}
