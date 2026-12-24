//! The body of the lifecycle routes that take only an operation identity.

use serde::Deserialize;
use soma::{
    DestroyMachineRequest, InspectMachineRequest, InstanceId, OperationId, StopMachineRequest,
};

use super::operation_id;
use crate::envelope::ApiError;

/// The body accepted by the lifecycle control routes that need no other input.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ControlBody {
    #[serde(default)]
    pub operation_id: Option<OperationId>,
}

impl ControlBody {
    /// Builds an inspect request for one instance.
    ///
    /// # Errors
    ///
    /// Returns a 500 refusal only if a generated operation identity is rejected by the facade.
    pub fn into_inspect(self, instance_id: InstanceId) -> Result<InspectMachineRequest, ApiError> {
        Ok(InspectMachineRequest::new(
            operation_id(self.operation_id)?,
            instance_id,
        ))
    }

    /// Builds a stop request for one instance.
    ///
    /// # Errors
    ///
    /// Returns a 500 refusal only if a generated operation identity is rejected by the facade.
    pub fn into_stop(self, instance_id: InstanceId) -> Result<StopMachineRequest, ApiError> {
        Ok(StopMachineRequest::new(
            operation_id(self.operation_id)?,
            instance_id,
        ))
    }

    /// Builds a destroy request for one instance.
    ///
    /// # Errors
    ///
    /// Returns a 500 refusal only if a generated operation identity is rejected by the facade.
    pub fn into_destroy(self, instance_id: InstanceId) -> Result<DestroyMachineRequest, ApiError> {
        Ok(DestroyMachineRequest::new(
            operation_id(self.operation_id)?,
            instance_id,
        ))
    }
}
