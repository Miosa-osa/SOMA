mod capacity;
pub(crate) mod checkpoint;
mod command;
mod create;
mod data_volumes;
pub(crate) mod destroy;
pub(crate) mod ended;
pub(crate) mod network;
mod pause;
pub(crate) mod prepared;
pub(crate) mod prewarm;
mod pty;
pub(crate) mod scope;
mod support;
pub(crate) mod suspension;
pub(crate) mod transfer;
mod volume;
mod volumes;
use create::{create, lifecycle};
use support::{control_body, optional_body, parse, refuse, success};
use volume::binding as volume_binding;

use soma::{ExecutionReceipt, FileCaller};

use crate::{
    capability::MissingCapability,
    envelope::{ApiError, Envelope, failure_body_with_result, render},
    facade::SandboxFacade,
    failure::{TURN_BUSY, managed_error, stated_since},
    filesystem::{FILE_BUSY_SINCE, FILE_TURN_WAIT, FilesystemBody, FilesystemReport},
    http::{request::Request, response::Response},
    report::{InspectionReport, SandboxReport, VolumeReady},
    resources::{ResourcesBody, ResourcesReport, nothing_applied, once, resize_refusal},
    route::{FilesystemOperation, Route, resolve},
    tenant::{TENANT_HEADER, identify},
    volumes::VOLUME_DEVICE,
    wire::CreateSandboxBody,
};

pub use prewarm::handle_prewarm;
pub use scope::ownerless;

/// Serves one request against the sandbox facade.
///
/// Identity is established before the route is resolved. That ordering is deliberate: an
/// unidentified caller learns only that it is unidentified, and cannot use the difference between
/// a 404 and a 405 to map the service's surface.
pub fn handle<F: SandboxFacade + ?Sized>(facade: &mut F, request: &Request) -> Response {
    // Held to the end: a failure is worded for the API version this request stated.
    let _answering = crate::failure::Answering::request(request);
    match identify(request.header(TENANT_HEADER))
        .and_then(|tenant| resolve(request).map(|route| (tenant, route)))
    {
        Ok((tenant, route)) => {
            let operation = route.operation();
            dispatch(facade, route, request, &tenant)
                .unwrap_or_else(|error| refuse(operation, error))
        }
        Err(error) => refuse("request", error),
    }
}

fn dispatch<F: SandboxFacade + ?Sized>(
    facade: &mut F,
    route: Route,
    request: &Request,
    tenant: &crate::tenant::TenantId,
) -> Result<Response, ApiError> {
    let body = request.body.as_slice();
    let operation = route.operation();
    scope::admit(facade, &route, tenant)?;
    match route {
        Route::CreateSandbox => create(facade, body, tenant),
        Route::ListSandboxes => scope::list(facade, operation, tenant),
        Route::Filesystem(instance_id, file_operation) => {
            filesystem(facade, instance_id, file_operation, request)
        }
        Route::Terminal(instance_id, terminal_operation) => {
            pty::serve(facade, instance_id, terminal_operation, body)
        }
        Route::GetSandbox(instance_id) => {
            let request = control_body(body)?.into_inspect(instance_id)?;
            let snapshot = facade.inspect(request).map_err(|f| managed_error(&f))?;
            Ok(success(
                200,
                operation,
                &InspectionReport {
                    reason: snapshot.stopped_reason(),
                    instance_id: snapshot.instance_id,
                    state: snapshot.state,
                    backend: snapshot.backend,
                },
                Some(&snapshot.receipt),
            ))
        }
        Route::PauseSandbox(instance_id) => {
            pause::serve(facade, instance_id, body, pause::Transition::Pause)
        }
        Route::ResumeSandbox(instance_id) => {
            pause::serve(facade, instance_id, body, pause::Transition::Resume)
        }
        Route::CheckpointSandbox(id) => checkpoint::serve(facade, &id, body, tenant),
        Route::KeptCheckpoints => checkpoint::kept::list(facade, operation, tenant),
        Route::ListCheckpoints(instance_id) => checkpoint::list(facade, &instance_id),
        Route::DiscardCheckpoint(instance_id) => checkpoint::discard(facade, &instance_id, body),
        Route::RestoreSandbox(instance_id) => checkpoint::restore(facade, instance_id, body),
        Route::ForkSandbox(source) => checkpoint::fork(facade, &source, body, tenant),
        Route::CheckpointTransfer(transfer) => transfer::serve(facade, &transfer, body, tenant),
        Route::StopSandbox(instance_id) => {
            let request = control_body(body)?.into_stop(instance_id.clone())?;
            let stop = request.operation_id().clone();
            let outcome = facade
                .stop(request)
                .map_err(|f| destroy::stopping_error(&f))?;
            crate::egress::forget(&instance_id);
            // The stop released the volume the sandbox was running with, and its answer says so:
            // the state a stopped sandbox's data is in is part of what a stop reports.
            let volume = volume::detach_for_stop(facade, &instance_id, &stop, tenant)?;
            let extra_volumes =
                volume::detach_data_volumes_for_stop(facade, &instance_id, &stop, tenant)?;
            Ok(success(
                200,
                operation,
                &SandboxReport {
                    volume,
                    extra_volumes,
                    ..SandboxReport::new(outcome.instance_id, "stopped")
                },
                Some(&outcome.receipt),
            ))
        }
        Route::DestroySandbox(instance_id) => {
            destroy::destroy(facade, operation, &instance_id, body, tenant)
        }
        // A tunnel is a connection, not a request and a response: the server hands it to the
        // tunnel pump before a handler runs, so reaching this arm means the caller used a
        // framing that cannot carry one.
        Route::Tunnel(..) => Err(ApiError::new(
            426,
            "upgrade_required",
            "a tunnel needs `Connection: Upgrade` and `Upgrade: soma-tunnel` over HTTP/1.1",
            false,
        )),
        Route::Resources(instance_id, change) => resources(facade, &instance_id, change, body),
        Route::Network(id, network_route) => network::serve(facade, &id, &network_route, body),
        Route::Prewarm(_) | Route::Version => Err(ApiError::not_found()),
        Route::SuspendSandbox(id) => suspension::suspend(facade, &id, tenant, body),
        Route::ResumeSuspension(id) => suspension::resume(facade, &id, body, tenant),
        Route::DestroySuspension(id) => suspension::destroy(facade, &id, tenant),
        Route::PrunePrepared => prepared::prune(facade, operation, body, tenant),
        Route::ListPrepared => prepared::catalog(operation, tenant),
        Route::PublishPrepared => prepared::publish(operation, body, tenant),
        Route::Capacity => capacity::report(facade, operation, tenant),
        Route::Autosize(id, change) => crate::autosize::serve(facade, &id, change, body),
        Route::RunCommand(instance_id) => command::run(facade, operation, instance_id, request),
        Route::Volume(volume_operation, path_volume) => {
            volumes::serve(facade, volume_operation, path_volume, body, tenant)
        }
    }
}

/// Reads or changes a running sandbox's CPU and memory.
///
/// A read, and a change that left a dimension unchanged, answer `200`. A change that applied
/// nothing and was refused (an old Generation, a failed attempt) is a `409` carrying the same
/// report, so the reason is in the place a success would have put the numbers.
fn resources<F: SandboxFacade + ?Sized>(
    facade: &mut F,
    instance_id: &soma::InstanceId,
    change: bool,
    body: &[u8],
) -> Result<Response, ApiError> {
    let operation = if change {
        "sandbox.resize"
    } else {
        "sandbox.resources"
    };
    let (request, operation_id) = if change {
        let parsed = parse::<ResourcesBody>(body)?;
        let operation_id = parsed.operation()?.map(str::to_owned);
        (parsed.into_request()?, operation_id)
    } else {
        (soma_local::ResizeRequest::default(), None)
    };
    let mut apply = || {
        let owners_size = request
            .memory_mb
            .and_then(|size| suspension::at_work::OwnersSize::asked(instance_id, size));
        if change {
            // Before the request too: the host answers callers in order, so a change the automatic
            // sizing decided meanwhile would follow this one and replace it.
            crate::autosize::size_changed(instance_id);
        }
        let resized = facade.resize(instance_id, request);
        if change {
            crate::autosize::size_changed(instance_id);
        }
        if let Some(owners_size) = owners_size {
            owners_size.answered(&resized);
        }
        if let (Some(size), Ok(outcome)) = (request.memory_mb, &resized)
            && !matches!(
                outcome.memory.state,
                soma_local::DimensionState::Unsupported | soma_local::DimensionState::Failed
            )
        {
            crate::autosize::owed::owner_set(instance_id, size);
        }
        let outcome = resized.map_err(resize_refusal)?;
        let report = ResourcesReport::new(instance_id, operation_id.as_deref(), &outcome);
        if change && nothing_applied(&outcome) {
            let error = ApiError::new(
                409,
                "resize_not_applied",
                "nothing was applied; the report says why for each dimension",
                false,
            );
            let body = failure_body_with_result(operation, error, &report);
            return Ok(Response::new(409, body));
        }
        Ok(success(200, operation, &report, None))
    };
    match &operation_id {
        Some(id) => once(instance_id, id, request, apply),
        None => apply(),
    }
}

/// Serves one filesystem operation, or reports the backend that cannot hold a machine for it.
///
/// A backend answering `Unsupported` here is not failing: it has no machine a later call could
/// address, so there is nothing for the operation to reach. That is exactly what the missing
/// capability names, so it is reported as the capability rather than as a backend fault.
fn filesystem<F: SandboxFacade + ?Sized>(
    facade: &mut F,
    instance_id: soma::InstanceId,
    file_operation: FilesystemOperation,
    request: &Request,
) -> Result<Response, ApiError> {
    let bounded = request.bounds_file_wait || stated_since(FILE_BUSY_SINCE);
    let caller = if bounded {
        let caller = FileCaller::waiting_at_most(request.caller.clone(), FILE_TURN_WAIT);
        Some(caller)
    } else {
        request.caller.clone()
    };
    let request = parse::<FilesystemBody>(&request.body)?
        .into_facade(instance_id, file_operation)?
        .asked_by(caller);
    let listed_from = match request.operation() {
        soma::FileOperation::ReadDirectoryFrom { offset, .. } => *offset,
        _ => 0,
    };
    let outcome = facade.file(request).map_err(|failure| match failure {
        soma::ManagedFailure::Backend(soma::BackendFailureKind::Unsupported) => {
            MissingCapability::GuestFilesystemTransfer.error()
        }
        soma::ManagedFailure::Backend(soma::BackendFailureKind::MachineBusy) if bounded => {
            TURN_BUSY
        }
        failure => managed_error(&failure),
    })?;
    let report = FilesystemReport::new(outcome.instance_id, outcome.operation, &outcome.answer)
        .continued_from(listed_from);
    Ok(success(200, "sandbox.filesystem", &report, None))
}
