//! Create a sandbox and answer a lifecycle change.

mod extra_volumes;

use crate::owners::Resource;

use super::{
    ApiError, CreateSandboxBody, Envelope, ExecutionReceipt, MissingCapability, Response,
    SandboxFacade, SandboxReport, VOLUME_DEVICE, VolumeReady, managed_error, parse, render,
    success, volume_binding,
};

pub(super) fn create<F: SandboxFacade + ?Sized>(
    facade: &mut F,
    body: &[u8],
    tenant: &crate::tenant::TenantId,
) -> Result<Response, ApiError> {
    let body = parse::<CreateSandboxBody>(body)?;
    let named_volume = body.volume_id.clone();
    let extra_specs = body.extra_volumes.clone();
    // The tier a create named is stated back on success, so a caller can tell a service that
    // read the field from one that never did. It is the word of the request, not a weight read
    // from the machine: the engine refuses a replay that adds or removes `eco` (ADR 0101), and
    // whether a cgroup took the weight is not known here.
    let named_tier = body.cpu_tier.is_some();
    let network = body.network;
    let (instance_id, request) = body.into_facade()?;
    extra_volumes::validate_specs(facade, &extra_specs, tenant)?;
    let cpu_tier = named_tier.then(|| request.cpu_tier().as_str());
    // The identity is the caller's before anything is built on it, and a create that fails
    // gives a newly taken identity back.
    let held = super::scope::launching(facade, &instance_id)?;
    let claimed = super::scope::claim_launch(facade, &instance_id, tenant)?;
    let created = launch(
        facade,
        &instance_id,
        request,
        named_volume.as_deref(),
        &extra_specs,
        tenant,
        (cpu_tier, network),
    );
    if claimed && created.is_err() {
        drop(held);
        super::ended::give_back(facade, &instance_id);
    }
    created
}

#[allow(clippy::too_many_arguments)]
fn launch<F: SandboxFacade + ?Sized>(
    facade: &mut F,
    instance_id: &soma::InstanceId,
    request: soma::LaunchMachineRequest,
    named_volume: Option<&str>,
    extra_specs: &[crate::wire::ExtraVolumeSpec],
    tenant: &crate::tenant::TenantId,
    (cpu_tier, network): (Option<&'static str>, Option<crate::wire::NetworkBody>),
) -> Result<Response, ApiError> {
    // A start that names its volume binds that file and no other: the host resolves it from the
    // volume this Instance owns, and a disagreement between the two is refused rather than
    // resolved by guessing which is right.
    let (request, volume, fsck, _starting) = match named_volume {
        Some(named) => {
            super::scope::require(facade, Resource::Volume, named, tenant)?;
            // Until the machine is up nothing on the host says that the volume is in use, and the
            // stop of the machine before this one detaches it.
            let starting = super::volumes::changing(facade, named)?;
            let (attachment, fsck) = volume_binding(facade, instance_id, named)?;
            (
                request.with_volume(attachment),
                Some(VolumeReady {
                    volume_id: named.to_ascii_lowercase(),
                    state: "attached",
                    device: VOLUME_DEVICE,
                }),
                Some(fsck),
                Some(starting),
            )
        }
        None => (request, None, None, None),
    };
    // Refused before a machine is built rather than answered 201 with an identity that dies
    // with this connection. A caller that keeps the identity and returns is the whole point of
    // the create route, and there would be nothing here for it to return to.
    if !facade.hosts_addressable_sandboxes() {
        return Err(MissingCapability::DurableMachineHosting.error());
    }
    let outcome = facade.launch(request).map_err(|f| managed_error(&f))?;
    // Recorded only now: the launch is what proves the network. A create replayed for a sandbox
    // that is up keeps the window this service still has to close, and one that names no network
    // is told too, because it may have replaced a lost machine that had a window open.
    crate::egress::launched(
        instance_id,
        outcome.receipt.operation_id(),
        network.map(|named| (named.egress.word(), named.windowed)),
    );
    let attached_extras = extra_volumes::attach_all_or_rollback(
        facade,
        &outcome.instance_id,
        outcome.receipt.operation_id(),
        extra_specs,
        tenant,
    )?;
    // A created sandbox answers 201, matching what a provider contract expects of a create call
    // that produced a new addressable resource.
    Ok(Response::new(
        201,
        render(&Envelope::success(
            "sandbox.create",
            &SandboxReport {
                volume,
                fsck,
                cpu_tier,
                network: network.map(crate::wire::NetworkBody::echo),
                extra_volumes: attached_extras,
                ..SandboxReport::new(outcome.instance_id, "ready")
            },
            Some(&outcome.receipt),
        )),
    ))
}

pub(super) fn lifecycle(
    operation: &'static str,
    state: &'static str,
    instance_id: &soma::InstanceId,
    receipt: &ExecutionReceipt,
) -> Response {
    success(
        200,
        operation,
        &SandboxReport::new(instance_id.clone(), state),
        Some(receipt),
    )
}
