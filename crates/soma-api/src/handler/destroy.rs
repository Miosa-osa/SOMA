//! Destroy a sandbox, and say what of it the host kept (ADR 0093, ADR 0104).

use serde::{Deserialize, Serialize};
use soma::{
    DestroyMachineRequest, GenerationId, InstanceId, ManagedFailure, OperationId,
    StateStoreFailureKind,
};

use super::{
    ApiError, Response, SandboxFacade, SandboxReport, checkpoint::refusal, managed_error,
    optional_body, success, volume,
};

/// What a stop, a suspension or a destroy answers when another operation still held the sandbox
/// once the request had waited [`crate::local::TERMINATION_TURN_WAIT`] for it.
///
/// The request holds a pooled facade while it waits, and a stop waits for the command its sandbox
/// is running, so the wait has an end. A stop or a suspension that met it changed nothing. A
/// destroy is answered this way only once the record says the sandbox is ending: a running
/// machine is recorded as being destroyed, so no new command starts on it, and a launch still in
/// flight is marked, so it rolls back instead of publishing. A destroy that gave up over no
/// record, or over a sandbox that had ended, is answered from that record instead. Each may be
/// sent again, and a destroy is what ends a sandbox whose command will not.
const TURN_BUSY: ApiError = ApiError::new(
    429,
    "turn_busy",
    "another operation still holds the sandbox, most often a running command; retry, or destroy \
     the sandbox to end it without waiting",
    true,
);

/// The refusal of a request that ends a sandbox.
///
/// The store reports a turn that was not free in time, and a record another request changed
/// first, as the same conflict. Both mean the sandbox is in use and the request may be repeated.
///
/// `turn_busy` is sent only to a request that stated the API version that added it to these
/// routes. Every other caller is answered what the same conflict answered before, the retryable
/// `500 state_store_failure`.
pub(super) fn ending_error(failure: &ManagedFailure) -> ApiError {
    match failure {
        ManagedFailure::StateStore(StateStoreFailureKind::Conflict)
            if crate::failure::named_codes_known() =>
        {
            TURN_BUSY
        }
        other => managed_error(other),
    }
}

/// The refusal of a stop, which alone may be sent again after it found an interrupted command.
pub(super) fn stopping_error(failure: &ManagedFailure) -> ApiError {
    match failure {
        ManagedFailure::Operation(failure) => crate::failure::stop_error(failure),
        other => ending_error(other),
    }
}

/// What a destroy accepts: its operation identity, and whether its checkpoints go with it.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DestroyBody {
    #[serde(default)]
    operation_id: Option<OperationId>,
    /// Discard every checkpoint the sandbox published before destroying it.
    ///
    /// Left out, a sandbox with a published checkpoint is stopped and kept, so the checkpoint
    /// stays restorable and forkable, and the answer names what was kept.
    #[serde(default)]
    discard_checkpoints: bool,
}

/// One checkpoint a destroy left on the host, with what a discard of it needs.
#[derive(Serialize)]
struct Retained {
    checkpoint_id: OperationId,
    state_digest: String,
}

#[derive(Serialize)]
struct DestroyReport {
    #[serde(flatten)]
    sandbox: SandboxReport,
    /// The checkpoints still published after the destroy.
    ///
    /// Absent when they could not be read, when this facade cannot list them, or while the files
    /// of a discarded one remain.
    ///
    /// Any entry means the host stopped the sandbox and kept its record and these checkpoints.
    #[serde(skip_serializing_if = "Option::is_none")]
    retained_checkpoints: Option<Vec<Retained>>,
}

/// Destroys a sandbox, then forgets its sizing policy and detaches the volume it ran with.
///
/// A discard that cannot be confirmed refuses the destroy before it starts, so a caller that
/// asked for nothing to be kept is never told `destroyed` while a checkpoint remains unseen.
/// The discards and the destroy are not one transaction: a destroy refused after them leaves the
/// sandbox as it was without its checkpoints, and the same request repeated finishes it.
pub(super) fn destroy<F: SandboxFacade + ?Sized>(
    facade: &mut F,
    operation: &'static str,
    instance_id: &InstanceId,
    body: &[u8],
    tenant: &crate::tenant::TenantId,
) -> Result<Response, ApiError> {
    let body: DestroyBody = optional_body(body)?;
    let request = DestroyMachineRequest::new(
        crate::wire::operation_id(body.operation_id)?,
        instance_id.clone(),
    );
    if body.discard_checkpoints {
        let published = facade.checkpoints(instance_id).map_err(refusal::listing)?;
        for receipt in published {
            let digest = GenerationId::new(receipt.state_digest)
                .map_err(|_| refusal::listing(soma_local::CheckpointFailure::Storage))?;
            facade
                .discard_checkpoint(instance_id, &receipt.checkpoint_id, &digest)
                .map_err(refusal::discard)?;
        }
        // An earlier discard that retired a checkpoint and could not remove it is in no listing.
        facade
            .finish_checkpoint_discards(instance_id)
            .map_err(refusal::discard)?;
    }
    let destroy = request.operation_id().clone();
    let outcome = facade.destroy(request).map_err(|f| ending_error(&f))?;
    crate::autosize::forget(instance_id);
    crate::egress::forget(instance_id);
    volume::detach_for_destroy(facade, instance_id, &destroy, tenant);
    // Unfinished discards are files no listing shows, so a list is only given once none is left.
    let retained_checkpoints = facade
        .finish_checkpoint_discards(instance_id)
        .and_then(|()| facade.checkpoints(instance_id))
        .ok()
        .map(|published| {
            published
                .into_iter()
                .map(|receipt| Retained {
                    checkpoint_id: receipt.checkpoint_id,
                    state_digest: receipt.state_digest,
                })
                .collect()
        });
    Ok(success(
        200,
        operation,
        &DestroyReport {
            sandbox: SandboxReport::new(outcome.instance_id, "destroyed"),
            retained_checkpoints,
        },
        Some(&outcome.receipt),
    ))
}
