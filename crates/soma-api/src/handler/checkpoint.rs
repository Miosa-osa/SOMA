use soma::{InstanceId, ManagedFailure, OperationId};

use crate::{
    envelope::ApiError, facade::SandboxFacade, http::response::Response, report::SandboxReport,
};

pub(super) mod cloned;
pub(crate) mod guest;
pub(super) mod kept;
#[cfg(test)]
pub(crate) use kept::TenantRequestBody;
mod launched;
mod published;
pub(crate) mod refusal;
pub(super) use published::{keep_owners, kept_for, list, own_again};

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CheckpointBody {
    operation_id: OperationId,
    #[serde(default)]
    flush_timeout_ms: Option<guest::FlushTimeout>,
    tenant_request: Option<kept::TenantRequestBody>,
}

pub(super) fn serve<F: SandboxFacade + ?Sized>(
    facade: &mut F,
    instance: &InstanceId,
    body: &[u8],
    tenant: &crate::tenant::TenantId,
) -> Result<Response, ApiError> {
    let body: CheckpointBody = super::parse(body)?;
    let operation = &body.operation_id;
    let flush_millis = body.flush_timeout_ms.map(guest::FlushTimeout::millis);
    let receipt = match &body.tenant_request {
        Some(request) => kept::capture(facade, instance, operation, request, tenant, flush_millis)?,
        None => facade
            .checkpoint(instance, operation, flush_millis)
            .map_err(refusal::capture)?,
    };
    keep_owners(facade);
    let taken = guest::Taken::of(facade, receipt, body.flush_timeout_ms.is_some());
    Ok(super::success(200, "sandbox.checkpoint", &taken, None))
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DiscardBody {
    checkpoint_id: OperationId,
    state_digest: soma::GenerationId,
}

pub(super) fn discard<F: SandboxFacade + ?Sized>(
    facade: &mut F,
    instance: &InstanceId,
    body: &[u8],
) -> Result<Response, ApiError> {
    let body: DiscardBody = super::parse(body)?;
    facade
        .discard_checkpoint(instance, &body.checkpoint_id, &body.state_digest)
        .map_err(refusal::discard)?;
    Ok(super::success(
        200,
        "sandbox.checkpoint.discard",
        &serde_json::json!({
            "instance_id": instance,
            "checkpoint_id": body.checkpoint_id,
            "state": "absent",
        }),
        None,
    ))
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RestoreBody {
    operation_id: OperationId,
    checkpoint_id: OperationId,
    image: String,
    /// Left out, the sandbox restores with the shape and name its record holds (ADR 0093).
    shape: Option<soma::MachineShape>,
    name: Option<soma::MachineName>,
    /// Asks the host not to end the restored machine for idleness; no record holds it (ADR 0102).
    #[serde(default)]
    keep_alive: bool,
}

pub(super) fn restore<F: SandboxFacade + ?Sized>(
    facade: &mut F,
    instance: InstanceId,
    body: &[u8],
) -> Result<Response, ApiError> {
    try_restore(facade, instance, body, None, |stated| stated, |_, _| {})
}

/// A restore for `owner`, launching what `image` reads the body's stated image as. `failed` is
/// told why a launch the facade was asked for came to nothing.
pub(crate) fn restore_as<F: SandboxFacade + ?Sized>(
    facade: &mut F,
    instance: InstanceId,
    body: &[u8],
    owner: soma::MachineName,
    image: impl FnOnce(String) -> String,
    failed: impl FnOnce(&mut F, &ManagedFailure),
) -> Response {
    try_restore(facade, instance, body, Some(owner), image, failed)
        .unwrap_or_else(|error| super::refuse("sandbox.restore", error))
}

fn try_restore<F: SandboxFacade + ?Sized>(
    facade: &mut F,
    instance: InstanceId,
    body: &[u8],
    owner: Option<soma::MachineName>,
    image: impl FnOnce(String) -> String,
    failed: impl FnOnce(&mut F, &ManagedFailure),
) -> Result<Response, ApiError> {
    if !facade.hosts_addressable_sandboxes() {
        return Err(super::MissingCapability::DurableMachineHosting.error());
    }
    let body: RestoreBody = super::parse(body)?;
    // The runner ends a sandbox by its own lifetime rules, and its create accepts no such field.
    if body.keep_alive && owner.is_some() {
        return Err(ApiError::invalid("`keep_alive` is not accepted here"));
    }
    let _launching = super::scope::launching(facade, &instance)?;
    let image = soma::OciImage::parse(image(body.image))
        .map_err(|_| ApiError::invalid("the image reference is not a valid OCI reference"))?;
    let shape = launched::shape(facade, &instance, body.shape)?;
    // A restored machine is the runner's to end as a created one is, so its host never does.
    let by_runner = owner.is_some();
    let keep_alive = body.keep_alive || by_runner;
    let name = match owner {
        Some(owner) => Some(owner),
        None => launched::name(facade, &instance, body.name)?,
    };
    let operation = body.operation_id.clone();
    let mut request = soma::LaunchMachineRequest::new(body.operation_id, instance, image, shape)
        .with_keep_alive(keep_alive);
    if let Some(name) = name {
        request = request.with_name(name);
    }
    let result = facade
        .restore(request, &body.checkpoint_id)
        .map_err(|failure| {
            failed(facade, &failure);
            super::managed_error(&failure)
        })?;
    // What is on record here is of the machine that ended. The runner keeps a record of its own.
    if !by_runner {
        crate::egress::restored(&result.instance_id, &operation);
    }
    Ok(super::lifecycle(
        "sandbox.restore",
        "ready",
        &result.instance_id,
        &result.receipt,
    ))
}

/// The caller supplies the child identity from its committed placement record.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ForkBody {
    operation_id: OperationId,
    checkpoint_id: OperationId,
    instance_id: InstanceId,
    image: String,
    /// Left out, the child takes the shape and name the source's record holds (ADR 0093).
    shape: Option<soma::MachineShape>,
    name: Option<soma::MachineName>,
    /// Asks the host not to end the child for idleness; the source's own choice is not copied.
    #[serde(default)]
    keep_alive: bool,
}

pub(super) fn fork<F: SandboxFacade + ?Sized>(
    facade: &mut F,
    source: &InstanceId,
    body: &[u8],
    tenant: &crate::tenant::TenantId,
) -> Result<Response, ApiError> {
    if !facade.hosts_addressable_sandboxes() {
        return Err(super::MissingCapability::DurableMachineHosting.error());
    }
    let body: ForkBody = super::parse(body)?;
    if &body.instance_id == source {
        return Err(ApiError::invalid(
            "fork requires a distinct destination instance",
        ));
    }
    let image = soma::OciImage::parse(body.image)
        .map_err(|_| ApiError::invalid("the image reference is not a valid OCI reference"))?;
    let shape = launched::shape(facade, source, body.shape)?;
    let name = launched::name(facade, source, body.name)?.ok_or_else(|| {
        ApiError::invalid("the source was created without a name; state `name` for the fork")
    })?;
    let destination = body.instance_id.clone();
    let held = super::scope::launching(facade, &destination)?;
    let claimed = super::scope::claim_launch(facade, &destination, tenant)?;
    let request =
        soma::LaunchMachineRequest::new(body.operation_id, body.instance_id, image, shape)
            .with_name(name)
            .with_keep_alive(body.keep_alive);
    let checkpoint = &body.checkpoint_id;
    let forked =
        cloned::claim(facade, (source, checkpoint), &destination, tenant).and_then(|copies| {
            facade
                .fork(request, source, checkpoint)
                .map(|forked| (forked, copies))
                .map_err(|failure| super::managed_error(&failure))
        });
    let (result, copies) = match forked {
        Ok(forked) => forked,
        Err(refusal) => {
            drop(held);
            if claimed {
                super::ended::give_back(facade, &destination);
            }
            return Err(refusal);
        }
    };
    let volume = cloned::bound(facade, &destination, copies, tenant);
    Ok(super::success(
        200,
        "sandbox.fork",
        &SandboxReport {
            volume,
            ..SandboxReport::new(result.instance_id, "ready")
        },
        Some(&result.receipt),
    ))
}

pub(crate) fn fork_as<F: SandboxFacade + ?Sized>(
    facade: &mut F,
    request: soma::LaunchMachineRequest,
    source: &InstanceId,
    checkpoint: &OperationId,
    sandbox_id: &str,
    failed: impl FnOnce(&mut F, &ManagedFailure),
) -> Response {
    match facade.fork(request, source, checkpoint) {
        Ok(result) => super::success(
            200,
            "sandbox.fork",
            &serde_json::json!({
                "sandbox_id": sandbox_id,
                "state": "ready",
                "receipt": result.receipt,
            }),
            None,
        ),
        Err(failure) => {
            failed(facade, &failure);
            super::refuse("sandbox.fork", super::managed_error(&failure))
        }
    }
}
