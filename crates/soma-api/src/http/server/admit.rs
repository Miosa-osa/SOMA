//! The places a request takes before it is given a facade.

use crate::{
    admission::{CreateAdmission, CreatePermit, TurnPermit, TurnUse},
    envelope::failure_body,
    http::{request::Request, response::Response},
    route::{NetworkRoute, Route, resolve},
    tenant::{TENANT_HEADER, identify},
};

/// The places one request holds for as long as it is served.
#[derive(Default)]
pub(super) struct Permits {
    _create: Option<CreatePermit>,
    _turn: Option<TurnPermit>,
}

/// The sandbox whose turn `route` waits for, and what the wait is counted as.
///
/// The public runner asks this too, for the requests it hands to the loopback handler, so the two
/// surfaces count the same requests the same way against the one pool they lease from.
///
/// A pause, a resume, a checkpoint, an inspection, a tunnel's dial and a change of the egress
/// window do not take the Instance's turn, but each asks the machine's host, which answers one
/// request at a time: behind a running command they wait as long as a file call does, holding a
/// facade. They are counted as work for that reason. Reading the network record asks no host.
pub(crate) const fn turn_use(route: &Route) -> Option<(&soma::InstanceId, TurnUse)> {
    match route {
        Route::RunCommand(instance)
        | Route::Filesystem(instance, _)
        | Route::Terminal(instance, _)
        | Route::GetSandbox(instance)
        | Route::PauseSandbox(instance)
        | Route::ResumeSandbox(instance)
        | Route::CheckpointSandbox(instance)
        | Route::Tunnel(instance, _)
        | Route::Network(instance, NetworkRoute::Open | NetworkRoute::Close(_)) => {
            Some((instance, TurnUse::Work))
        }
        Route::StopSandbox(instance) | Route::SuspendSandbox(instance) => {
            Some((instance, TurnUse::Stop))
        }
        Route::DestroySandbox(instance) => Some((instance, TurnUse::Destroy)),
        _ => None,
    }
}

/// Holds the places a request needs for as long as it is served, or refuses it at once.
///
/// Every route that starts a machine takes a create's place, and every route that waits for a
/// sandbox's turn, or for its machine's host, takes one of that sandbox's, of its own kind. Only an identified request is counted. Anything
/// else, including a create the handler is about to refuse as unidentified, passes with no permit,
/// so a caller learns it is unidentified before it learns anything about this runner's load.
pub(super) fn admit(request: &Request, admission: &CreateAdmission) -> Result<Permits, Response> {
    let (Ok(tenant), Ok(route)) = (identify(request.header(TENANT_HEADER)), resolve(request))
    else {
        return Ok(Permits::default());
    };
    let operation = route.operation();
    match &route {
        Route::CreateSandbox
        | Route::ForkSandbox(_)
        | Route::RestoreSandbox(_)
        | Route::ResumeSuspension(_) => {
            let create = admission.try_admit().ok_or_else(|| {
                let busy = CreateAdmission::busy();
                // Zero, because the refusal says nothing about when this runner frees up: the
                // caller should go to another runner now rather than wait for this one.
                Response::new(busy.status(), failure_body(operation, busy)).with_retry_after(0)
            })?;
            Ok(Permits {
                _create: Some(create),
                _turn: None,
            })
        }
        _ => {
            let Some((instance, turn_use)) = turn_use(&route) else {
                return Ok(Permits::default());
            };
            let turn = admission
                .turns()
                .try_admit(&tenant, instance, turn_use)
                .map_err(|busy| Response::new(busy.status(), failure_body(operation, busy)))?;
            Ok(Permits {
                _create: None,
                _turn: Some(turn),
            })
        }
    }
}
