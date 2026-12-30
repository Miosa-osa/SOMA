//! Tunnel and autosize routes, and the method checks every route shares.

use super::{ApiError, InstanceId, Method, Request, Route, path_instance_id};

pub(super) fn tunnel(method: Method, instance: InstanceId, port: &str) -> Result<Route, ApiError> {
    let port = port
        .parse::<u16>()
        .ok()
        .filter(|port| *port != 0)
        .ok_or_else(|| {
            ApiError::new(
                400,
                "invalid_port",
                "the tunnel port must be 1 to 65535",
                false,
            )
        })?;
    match method {
        Method::Get => Ok(Route::Tunnel(instance, port)),
        _ => Err(ApiError::method_not_allowed()),
    }
}

pub(super) fn autosize(request: &Request, instance: &str) -> Result<Route, ApiError> {
    let instance_id = path_instance_id(instance)?;
    match request.method {
        Method::Get => Ok(Route::Autosize(instance_id, false)),
        Method::Put => Ok(Route::Autosize(instance_id, true)),
        _ => Err(ApiError::method_not_allowed()),
    }
}

/// Resolves what follows `/v1/sandboxes/{instance}/checkpoints`: capture, list and discard.
pub(super) fn checkpoints(
    request: &Request,
    instance: InstanceId,
    rest: &[&str],
) -> Result<Route, ApiError> {
    match (rest, request.method) {
        ([], Method::Post) => Ok(Route::CheckpointSandbox(instance)),
        ([], Method::Get) => Ok(Route::ListCheckpoints(instance)),
        (["discard"], Method::Post) => Ok(Route::DiscardCheckpoint(instance)),
        ([] | ["discard"], _) => Err(ApiError::method_not_allowed()),
        _ => Err(ApiError::not_found()),
    }
}

/// Resolves what follows `/v1/checkpoints`: the listing, and moving captures off the host.
pub(super) fn host_checkpoints(request: &Request, rest: &[&str]) -> Result<Route, ApiError> {
    match rest {
        [] => get_only(request, Route::KeptCheckpoints),
        _ => super::transfer::resolve(request.method, rest).map(Route::CheckpointTransfer),
    }
}

pub(super) fn prepared(request: &Request, rest: &[&str]) -> Result<Route, ApiError> {
    match rest {
        [] => get_only(request, Route::ListPrepared),
        ["generations"] => post_only(request, Route::PublishPrepared),
        ["prune"] => post_only(request, Route::PrunePrepared),
        _ => Err(ApiError::not_found()),
    }
}

pub(super) fn volumes(request: &Request, rest: &[&str]) -> Result<Route, ApiError> {
    use crate::volumes::VolumeOperation;
    match rest {
        ["attach"] => post_only(request, Route::Volume(VolumeOperation::Attach, None)),
        ["detach"] => post_only(request, Route::Volume(VolumeOperation::Detach, None)),
        ["destroy"] => post_only(request, Route::Volume(VolumeOperation::Destroy, None)),
        [id] => match request.method {
            Method::Get => Ok(Route::Volume(VolumeOperation::Read, Some((*id).to_owned()))),
            Method::Delete => Ok(Route::Volume(
                VolumeOperation::Destroy,
                Some((*id).to_owned()),
            )),
            _ => Err(ApiError::method_not_allowed()),
        },
        _ => Err(ApiError::not_found()),
    }
}

pub(super) fn get_only(request: &Request, route: Route) -> Result<Route, ApiError> {
    if request.method == Method::Get {
        Ok(route)
    } else {
        Err(ApiError::method_not_allowed())
    }
}

pub(super) fn post_only(request: &Request, route: Route) -> Result<Route, ApiError> {
    if request.method == Method::Post {
        Ok(route)
    } else {
        Err(ApiError::method_not_allowed())
    }
}
