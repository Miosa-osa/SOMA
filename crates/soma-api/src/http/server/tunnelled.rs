//! The tunnel route, which takes its connection over instead of answering a response on it.

use std::{
    io::{BufReader, Write},
    sync::Arc,
};

use super::admit::turn_use;
use crate::{
    admission::TurnAdmission,
    envelope::{ApiError, failure_body},
    facade::SandboxFacade,
    handler::scope,
    http::{incoming::Incoming, request::Request, response::Response},
    route::Route,
    tenant::{TENANT_HEADER, identify},
    tunnel::{self, Refusal, TunnelTable},
    version::{API_VERSION, API_VERSION_HEADER},
};

/// Answers a tunnel request: refuses it, or switches the connection to the guest's stream.
pub(super) fn serve_tunnel<M, F>(
    reader: &BufReader<Incoming<'_>>,
    request: &Request,
    open_facade: &M,
    (tunnels, turns): (&Arc<TunnelTable>, &TurnAdmission),
    (instance_id, port): (&soma::InstanceId, u16),
) where
    M: Fn() -> Result<F, ApiError>,
    F: SandboxFacade,
{
    let stream = reader.get_ref().stream();
    let refuse = |error: ApiError| {
        let response = Response::new(error.status(), failure_body("sandbox.tunnel", error));
        let _ignored = response.write_to(&mut &*stream);
    };
    let tenant = match identify(request.header(TENANT_HEADER)) {
        Ok(tenant) => tenant,
        Err(error) => return refuse(error),
    };
    if !tunnel::asks_for_upgrade(request.header("connection"), request.header("upgrade")) {
        return refuse(ApiError::new(
            426,
            "upgrade_required",
            "a tunnel needs `Connection: Upgrade` and `Upgrade: soma-tunnel`",
            false,
        ));
    }
    // The dial asks the machine's host, which may be busy with a command, so it takes one of the
    // sandbox's places before it takes a facade, and gives it back when the guest has answered:
    // the tunnel itself holds no facade. The place is counted under the caller's own name.
    let route = Route::Tunnel(instance_id.clone(), port);
    let dialling = match turn_use(&route) {
        Some((instance, turn_use)) => match turns.try_admit(&tenant, instance, turn_use) {
            Ok(place) => Some(place),
            Err(busy) => return refuse(busy),
        },
        None => None,
    };
    // The owner is checked before a tunnel's place is taken, so a caller that does not own the
    // sandbox reads it as absent and never as full. The guest is dialled before the 101, so a
    // refusal reaches the caller as an HTTP status, and the facade goes back before the tunnel
    // starts.
    let opened = open_facade().and_then(|mut facade| {
        scope::admit(&mut facade, &route, &tenant)?;
        let share = (!tenant.is_platform()).then(|| tenant.as_str());
        let slot = tunnels
            .admit(share, instance_id.as_str(), port)
            .map_err(|refused| Refusal::from(refused).api_error())?;
        let guest = facade
            .tunnel(instance_id, port)
            .map_err(|failure| Refusal::from(failure).api_error())?;
        Ok((slot, guest))
    });
    drop(dialling);
    let (slot, guest) = match opened {
        Ok(opened) => opened,
        Err(error) => return refuse(error),
    };
    let answer = format!(
        "HTTP/1.1 101 Switching Protocols\r\nconnection: Upgrade\r\nupgrade: {}\r\n\
         {API_VERSION_HEADER}: {API_VERSION}\r\n\r\n",
        tunnel::UPGRADE_TOKEN
    );
    let mut writer = stream;
    if writer.write_all(answer.as_bytes()).is_err() {
        return;
    }
    // Bytes the caller sent behind its request are the stream's first bytes.
    let early = reader.buffer();
    if !early.is_empty() && (&guest).write_all(early).is_err() {
        return;
    }
    // The pump sets its own timeouts: a tunnel is held to its idle limit and to nothing else.
    tunnel::pump_blocking(stream, &guest, tunnels.policy().idle);
    drop(slot);
}
