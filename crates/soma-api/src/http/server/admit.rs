//! The places a request takes before it is given a facade.

use crate::{
    admission::{CreateAdmission, CreatePermit, TurnPermit, TurnUse},
    envelope::failure_body,
    http::{request::Request, response::Response},
    route::{NetworkRoute, Route, resolve},
    tenant::{TENANT_HEADER, identify},
    volumes::{VolumeBody, VolumeOperation},
};

/// The places one request holds for as long as it is served.
#[derive(Default)]
pub(super) struct Permits {
    _create: Option<CreatePermit>,
    _turn: Option<TurnPermit>,
}

/// What a route is counted as before it is given a facade.
enum Counted<'a> {
    /// It starts a machine, and takes one of the runner's places for that.
    Create,
    /// It waits for a sandbox's turn, or for its machine's host.
    Turn(&'a soma::InstanceId, TurnUse),
    /// It asks the host daemon for a volume, and perhaps the machine's host as well. The volume
    /// is the one a read names on its path; every other operation names a sandbox in its body.
    Volume(Option<&'a str>),
    /// It waits for no sandbox, or no tenant can send it.
    Free,
}

/// What `route` is counted as.
///
/// Every route is listed, with no default arm, so a new one does not compile until it says
/// whether it can hold a facade behind a sandbox.
const fn counted(route: &Route) -> Counted<'_> {
    match route {
        Route::CreateSandbox
        | Route::ForkSandbox(_)
        | Route::RestoreSandbox(_)
        | Route::ResumeSuspension(_) => Counted::Create,
        // The first three take the sandbox's turn. The others do not, but each asks the machine's
        // host, which answers one request at a time: behind a running command they wait as long
        // as a file call does, holding a facade, so they are counted as the same work. Reading
        // the size, or the automatic sizing, asks that host as changing it does.
        Route::RunCommand(instance)
        | Route::Filesystem(instance, _)
        | Route::Terminal(instance, _)
        | Route::GetSandbox(instance)
        | Route::PauseSandbox(instance)
        | Route::ResumeSandbox(instance)
        | Route::CheckpointSandbox(instance)
        | Route::Resources(instance, _)
        | Route::Autosize(instance, _)
        | Route::Tunnel(instance, _)
        | Route::Network(instance, NetworkRoute::Open | NetworkRoute::Close(_)) => {
            Counted::Turn(instance, TurnUse::Work)
        }
        Route::StopSandbox(instance) | Route::SuspendSandbox(instance) => {
            Counted::Turn(instance, TurnUse::Stop)
        }
        Route::DestroySandbox(instance) => Counted::Turn(instance, TurnUse::Destroy),
        Route::Volume(
            VolumeOperation::Attach
            | VolumeOperation::Detach
            | VolumeOperation::Destroy
            | VolumeOperation::Read,
            volume,
        ) => Counted::Volume(match volume {
            Some(volume) => Some(volume.as_str()),
            None => None,
        }),
        // These read or remove this service's own records and files, and wait for no sandbox: a
        // discard, of a checkpoint or a suspension, is refused when another call holds its target.
        Route::Network(_, NetworkRoute::Read)
        | Route::ListSandboxes
        | Route::ListCheckpoints(_)
        | Route::KeptCheckpoints
        | Route::DiscardCheckpoint(_)
        | Route::DestroySuspension(_)
        // Served without a facade.
        | Route::Prewarm(_)
        | Route::Version
        // Refused to every tenant but the platform before they do any work.
        | Route::Capacity
        | Route::PrunePrepared
        | Route::ListPrepared
        | Route::PublishPrepared
        | Route::CheckpointTransfer(_) => Counted::Free,
    }
}

/// The sandbox on the path of `route` that it waits for, and what the wait is counted as.
///
/// The public runner asks this too, for the requests it hands to the loopback handler, so the two
/// surfaces count the same requests the same way against the one pool they lease from. The runner
/// hands over no volume request, whose sandbox is in the body, and none that starts a machine.
pub(crate) const fn turn_use(route: &Route) -> Option<(&soma::InstanceId, TurnUse)> {
    match counted(route) {
        Counted::Turn(instance, turn_use) => Some((instance, turn_use)),
        Counted::Create | Counted::Volume(_) | Counted::Free => None,
    }
}

/// What a volume request is counted at: the volume a read names, or the sandbox the body names,
/// in one spelling. `None` is a body the handler refuses as malformed, which waits for nothing.
fn volume_place(volume: Option<&str>, body: &[u8]) -> Option<String> {
    match volume {
        Some(volume) => Some(format!("volume {}", volume.to_ascii_lowercase())),
        None => serde_json::from_slice::<VolumeBody>(body)
            .ok()
            .map(|body| body.instance_id.to_ascii_lowercase()),
    }
}

/// Holds the places a request needs for as long as it is served, or refuses it at once.
///
/// Every route that starts a machine takes a create's place, and every route that waits for a
/// sandbox's turn, for its machine's host or for a volume takes one of that sandbox's or volume's,
/// of its own kind. Only an identified request is counted. Anything else, including a create the
/// handler is about to refuse as unidentified, passes with no permit, so a caller learns it is
/// unidentified before it learns anything about this runner's load.
pub(super) fn admit(request: &Request, admission: &CreateAdmission) -> Result<Permits, Response> {
    let (Ok(tenant), Ok(route)) = (identify(request.header(TENANT_HEADER)), resolve(request))
    else {
        return Ok(Permits::default());
    };
    let operation = route.operation();
    let turns = admission.turns();
    let turn = match counted(&route) {
        Counted::Free => return Ok(Permits::default()),
        Counted::Create => {
            let create = admission.try_admit().ok_or_else(|| {
                let busy = CreateAdmission::busy();
                // Zero, because the refusal says nothing about when this runner frees up: the
                // caller should go to another runner now rather than wait for this one.
                Response::new(busy.status(), failure_body(operation, busy)).with_retry_after(0)
            })?;
            return Ok(Permits {
                _create: Some(create),
                _turn: None,
            });
        }
        Counted::Turn(instance, turn_use) => turns.try_admit(&tenant, instance, turn_use),
        Counted::Volume(volume) => {
            let Some(place) = volume_place(volume, &request.body) else {
                return Ok(Permits::default());
            };
            turns.try_admit_at(&tenant, &place, TurnUse::Work)
        }
    };
    let turn = turn.map_err(|busy| Response::new(busy.status(), failure_body(operation, busy)))?;
    Ok(Permits {
        _create: None,
        _turn: Some(turn),
    })
}
