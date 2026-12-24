//! The request and result of a managed suspension (ADR 0034).

use std::path::PathBuf;

use crate::{Backend, ExecutionReceipt, InstanceId, OperationId, OperationKind, StateStore};

use super::{Engine, ManagedFailure, machine_state::DurablePhase};

impl<B: Backend, S: StateStore> Engine<B, S> {
    /// The receipt of the suspension `operation` that ended `instance`, or `None` while the record
    /// is of anything else. A caller that lost the answer tells by it that the machine was
    /// already read, so nothing is staged for it a second time.
    ///
    /// # Errors
    ///
    /// Returns the durable-store failure if the record cannot be read.
    pub fn suspension_receipt(
        &mut self,
        instance: &InstanceId,
        operation: &OperationId,
    ) -> Result<Option<ExecutionReceipt>, ManagedFailure> {
        let stored = self.load_machine(instance)?;
        Ok(match stored.map(|stored| stored.machine.phase) {
            Some(DurablePhase::Terminal {
                operation: OperationKind::Suspend,
                operation_id,
                receipt,
                ..
            }) if &operation_id == operation => Some(*receipt),
            _ => None,
        })
    }
}

/// Suspend one exact Instance, staging its members in `staging` for the Suspension store.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SuspendMachineRequest {
    pub(super) operation_id: OperationId,
    pub(super) instance_id: InstanceId,
    pub(super) staging: PathBuf,
}

impl SuspendMachineRequest {
    #[must_use]
    pub const fn new(operation_id: OperationId, instance_id: InstanceId, staging: PathBuf) -> Self {
        Self {
            operation_id,
            instance_id,
            staging,
        }
    }
}

/// A suspended Instance's exact replay receipt; its status is `Suspended` or `Failed`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MachineSuspend {
    pub(super) receipt: ExecutionReceipt,
}

impl MachineSuspend {
    #[must_use]
    pub const fn receipt(&self) -> &ExecutionReceipt {
        &self.receipt
    }
}
