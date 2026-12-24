//! Lists what a sandbox has published, so a caller can reconcile its own records (ADR 0093).

use serde::Serialize;
use soma::InstanceId;
use soma_local::{CheckpointFailure, CheckpointReceipt};

use crate::{envelope::ApiError, facade::SandboxFacade, http::response::Response};

#[derive(Serialize)]
struct Published<'a> {
    instance_id: &'a InstanceId,
    checkpoints: Vec<CheckpointReceipt>,
}

/// What the sandbox has published, for the routes of this listener.
///
/// A facade that cannot list checkpoints at all has no store these routes could show or empty,
/// so here it reads as a sandbox with none. The runner's index does not read it that way.
///
/// # Errors
///
/// Returns the storage failure when the store is there and could not be read.
pub(in crate::handler) fn published<F: SandboxFacade + ?Sized>(
    facade: &mut F,
    instance: &InstanceId,
) -> Result<Vec<CheckpointReceipt>, CheckpointFailure> {
    match facade.checkpoints(instance) {
        Err(CheckpointFailure::Unsupported) => Ok(Vec::new()),
        listed => listed,
    }
}

/// Answers the receipt of every checkpoint the sandbox has published on this host.
///
/// Each entry is the receipt its capture answered, so a caller whose capture timed out can
/// record or discard what the host published without it. A sandbox with none answers an empty
/// list, and so does a host with no checkpoint store.
pub(in crate::handler) fn list<F: SandboxFacade + ?Sized>(
    facade: &mut F,
    instance: &InstanceId,
) -> Result<Response, ApiError> {
    let checkpoints = published(facade, instance).map_err(super::refusal::listing)?;
    Ok(super::super::success(
        200,
        "sandbox.checkpoint.list",
        &Published {
            instance_id: instance,
            checkpoints,
        },
        None,
    ))
}
