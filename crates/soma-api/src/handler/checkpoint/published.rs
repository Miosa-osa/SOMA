//! Lists what a sandbox has published, so a caller can reconcile its own records (ADR 0093).

use serde::Serialize;
use soma::InstanceId;
use soma_local::CheckpointReceipt;

use crate::{envelope::ApiError, facade::SandboxFacade, http::response::Response};

#[derive(Serialize)]
struct Published<'a> {
    instance_id: &'a InstanceId,
    checkpoints: Vec<CheckpointReceipt>,
}

/// Answers the receipt of every checkpoint the sandbox has published on this host.
///
/// Each entry is the receipt its capture answered, so a caller whose capture timed out can
/// record or discard what the host published without it. A sandbox with none answers an empty
/// list, and so does a host with no checkpoint store. A facade that cannot list checkpoints
/// refuses, because it cannot say there are none.
pub(in crate::handler) fn list<F: SandboxFacade + ?Sized>(
    facade: &mut F,
    instance: &InstanceId,
) -> Result<Response, ApiError> {
    let checkpoints = facade
        .checkpoints(instance)
        .map_err(super::refusal::listing)?;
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
