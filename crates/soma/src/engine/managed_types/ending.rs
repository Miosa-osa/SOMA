//! The requests that end an Instance: a stop and a destroy.

use crate::{InstanceId, OperationId};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StopMachineRequest {
    pub(in crate::engine) operation_id: OperationId,
    pub(in crate::engine) instance_id: InstanceId,
    pub(in crate::engine) ends_commands: bool,
}

impl StopMachineRequest {
    #[must_use]
    pub const fn new(operation_id: OperationId, instance_id: InstanceId) -> Self {
        Self {
            operation_id,
            instance_id,
            ends_commands: false,
        }
    }

    /// The same stop, ending a command the Instance is running instead of waiting for it.
    ///
    /// It ends the machine as a destroy does and is recorded as a stop. It is still a stop: it does
    /// not finish a destroy that was interrupted. A host that may have to keep an Instance it
    /// destroys asks for [`crate::Engine::destroy_machine_unless_kept`]. The machine is released by force ([`crate::CleanupReason::ForcedDestroy`]),
    /// so neither a command that may run for a day nor a guest that is slow to write what it
    /// holds is waited for, and what the guest had not written is lost.
    #[must_use]
    pub const fn ending_commands(mut self) -> Self {
        self.ends_commands = true;
        self
    }

    /// The operation this stop belongs to, which is the idempotency key a stop also carries to
    /// the volume transactions it drives.
    #[must_use]
    pub const fn operation_id(&self) -> &OperationId {
        &self.operation_id
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DestroyMachineRequest {
    pub(in crate::engine) operation_id: OperationId,
    pub(in crate::engine) instance_id: InstanceId,
}

impl DestroyMachineRequest {
    #[must_use]
    pub const fn new(operation_id: OperationId, instance_id: InstanceId) -> Self {
        Self {
            operation_id,
            instance_id,
        }
    }

    /// The Instance this destroy ends.
    #[must_use]
    pub const fn instance_id(&self) -> &InstanceId {
        &self.instance_id
    }

    /// The caller operation id identifying this destroy request.
    #[must_use]
    pub const fn operation_id(&self) -> &OperationId {
        &self.operation_id
    }
}
