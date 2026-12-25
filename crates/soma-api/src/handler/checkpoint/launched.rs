//! The shape and name a restore or fork leaves out, read from the source's record (ADR 0093).
//!
//! A restore and a fork are admitted only for the shape and name the source was launched with.
//! A caller that restated them from its own configuration was refused whenever that
//! configuration had moved since the launch, so a request may now leave either out and get what
//! the record holds. A request that states one is still held to it exactly.

use soma::{InstanceId, MachineName, MachineShape, ManagedFailure, ManagedStateError};

use crate::{envelope::ApiError, facade::SandboxFacade, failure::managed_error};

/// The shape to launch with: the one stated, or else the one `source` was launched with.
pub(super) fn shape<F: SandboxFacade + ?Sized>(
    facade: &mut F,
    source: &InstanceId,
    stated: Option<MachineShape>,
) -> Result<MachineShape, ApiError> {
    if let Some(shape) = stated {
        return Ok(shape);
    }
    if let Some(shape) = facade
        .recorded_shape(source)
        .map_err(|failure| managed_error(&failure))?
    {
        return Ok(shape);
    }
    if facade
        .holds(source)
        .map_err(|failure| managed_error(&failure))?
    {
        Err(ApiError::new(
            409,
            "shape_not_recorded",
            "this host holds no launch shape for the sandbox; state `shape` in the request",
            false,
        ))
    } else {
        Err(managed_error(&ManagedFailure::State(
            ManagedStateError::MachineNotFound,
        )))
    }
}

/// The name to launch with: the one stated, or else the one `source` was launched with, if any.
pub(super) fn name<F: SandboxFacade + ?Sized>(
    facade: &mut F,
    source: &InstanceId,
    stated: Option<MachineName>,
) -> Result<Option<MachineName>, ApiError> {
    match stated {
        Some(name) => Ok(Some(name)),
        None => facade
            .restore_owner(source)
            .map_err(|failure| managed_error(&failure)),
    }
}
