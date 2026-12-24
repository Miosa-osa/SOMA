//! `GET /v1/sandboxes/{id}/network` and the egress window routes under it (ADR 0096).

use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};
use soma::InstanceId;
use soma_local::{EgressSetFailure, EgressSetRequest};

use crate::{
    egress::{OWED_DENY, owed, try_turn, turn, windows},
    route::NetworkRoute,
    runner::{
        clock::iso8601_micros,
        windows::{MAX_WINDOW, Opening, Window, valid_window_id},
    },
};

use super::{ApiError, Response, SandboxFacade, parse, success};

mod refusal;

use refusal::refusal;

/// The body of an open: the egress to open, for how long, and the caller's name for the window.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OpenEgressBody {
    /// Only `"internet"`: public destinations, never the unfiltered network.
    pub egress: String,
    /// How long the window stays open, 1 to 900000 milliseconds.
    pub ttl_ms: u64,
    /// 1 to 64 letters, digits, `-`, `_` or `.`; the same id asked twice is the same window.
    pub window_id: String,
    /// Whether the resolvers are reachable while the window is open.
    #[serde(default = "resolvers_reachable")]
    pub dns: bool,
}

const fn resolvers_reachable() -> bool {
    true
}

/// An open window, as an open answers it.
#[derive(Debug, Serialize)]
struct WindowReport<'a> {
    instance_id: &'a InstanceId,
    window_id: &'a str,
    egress: &'static str,
    dns: bool,
    /// Whether the rules differed from before the call; `false` for a repeated open.
    changed: bool,
    expires_at: String,
}

/// A confirmed close.
#[derive(Debug, Serialize)]
struct ClosedReport<'a> {
    instance_id: &'a InstanceId,
    window_id: &'a str,
    egress: &'static str,
    closed: bool,
    changed: bool,
}

/// The network the create named, and what this service holds in force on it now.
///
/// It is this service's record, not a reading of the kernel. A null `base` is a sandbox whose
/// create named no network, or one this process did not create: its network is not stated here.
#[derive(Debug, Serialize)]
struct NetworkReport<'a> {
    instance_id: &'a InstanceId,
    base: Option<Base>,
    current: Option<Current>,
    window_id: Option<String>,
    expires_at: Option<String>,
}

#[derive(Debug, Serialize)]
struct Base {
    egress: &'static str,
    windowed: bool,
}

#[derive(Debug, Serialize)]
struct Current {
    egress: &'static str,
    dns: bool,
}

pub(super) fn serve<F: SandboxFacade + ?Sized>(
    facade: &mut F,
    instance_id: &InstanceId,
    route: &NetworkRoute,
    body: &[u8],
) -> Result<Response, ApiError> {
    match route {
        NetworkRoute::Read => Ok(read(instance_id, route.operation())),
        NetworkRoute::Open => open(facade, instance_id, body, route.operation()),
        NetworkRoute::Close(window_id) => close(facade, instance_id, window_id, route.operation()),
    }
}

/// The refusal of an open sent while another call is changing the sandbox's egress.
const OPENING: ApiError = ApiError::new(
    409,
    "egress_window_opening",
    "another request is changing this sandbox's egress; ask again",
    true,
);

fn open<F: SandboxFacade + ?Sized>(
    facade: &mut F,
    instance_id: &InstanceId,
    body: &[u8],
    operation: &'static str,
) -> Result<Response, ApiError> {
    let wanted = parse::<OpenEgressBody>(body)?;
    if wanted.egress != "internet" {
        return Err(ApiError::invalid("egress must be \"internet\""));
    }
    if !valid_window_id(&wanted.window_id) {
        return Err(ApiError::invalid(
            "window_id must be 1 to 64 letters, digits, '-', '_' or '.'",
        ));
    }
    let ttl = Duration::from_millis(wanted.ttl_ms);
    if ttl.is_zero() || ttl > MAX_WINDOW {
        return Err(ApiError::invalid(
            "ttl_ms must be between 1 and 900000 (fifteen minutes)",
        ));
    }
    let window = Window {
        id: wanted.window_id.clone(),
        dns: wanted.dns,
        expires: Instant::now() + ttl,
        opening: false,
    };
    // Held until the answer is recorded, so no close or expiry is recorded across this open. It
    // is not waited for: the change that holds it may be asking a host that does not answer, and
    // each open that waited would hold a facade meanwhile and then ask that host in its turn.
    let turn = try_turn(instance_id).ok_or(OPENING)?;
    if owed(instance_id) || windows().lapsed(instance_id) {
        // The deny owed since a restart or a failed close comes first: it may be open now. So
        // does the deny of a window that has run out and that the sweep has not shut yet.
        turn.deny(facade).map_err(refusal)?;
    }
    // Recorded before the host is asked, so a window whose answer is lost is still closed.
    match windows().begin_open(instance_id, window) {
        Opening::Fresh => {}
        Opening::Already(open) => {
            return Ok(success(
                200,
                operation,
                &report(instance_id, &open, false),
                None,
            ));
        }
        Opening::InFlight => {
            return Err(OPENING);
        }
        Opening::Conflict(_) => {
            return Err(ApiError::new(
                409,
                "egress_window_open",
                "another window is open on this sandbox; close it first",
                false,
            ));
        }
        // It ran out between the deny above and here, so it has not been denied: nothing is
        // opened over it, and the sweep, or the next request, denies it first.
        Opening::Lapsed(_) => return Err(refusal(EgressSetFailure::Unavailable)),
    }
    let asked = EgressSetRequest {
        open: true,
        dns: wanted.dns,
    };
    let failure = match facade.set_egress(instance_id, asked) {
        Ok(outcome) if outcome.open => {
            windows().opened(instance_id, &wanted.window_id);
            if let Some(open) = windows()
                .current(instance_id)
                .filter(|open| open.id == wanted.window_id && !open.opening)
            {
                return Ok(success(
                    200,
                    operation,
                    &report(instance_id, &open, outcome.changed),
                    None,
                ));
            }
            // The record went while the host was asked, as when the sandbox was forgotten. The
            // host is open with nothing to close it, so it is denied like any failed open.
            EgressSetFailure::FlipFailed
        }
        // The host answered that the egress is not open: it is closed again all the same.
        Ok(_) => EgressSetFailure::FlipFailed,
        Err(failure) => failure,
    };
    // The sandbox must end up denied before the caller is told the open failed. A close the
    // host does not confirm leaves a window recorded and due, so the sweep keeps asking.
    let _unconfirmed = turn.deny(facade);
    Err(refusal(failure))
}

/// A close always asks the host to deny, whatever this service remembers: it is idempotent, and
/// a service that lost its record still shuts the window. For the same reason it waits for the
/// sandbox's turn where an open does not: a close refused while an open is in flight would leave
/// that window open. The closes waiting are bounded by the sandbox's share of the facade pool.
fn close<F: SandboxFacade + ?Sized>(
    facade: &mut F,
    instance_id: &InstanceId,
    window_id: &str,
    operation: &'static str,
) -> Result<Response, ApiError> {
    let turn = turn(instance_id);
    // Another window's id is not this window's to close. A deny this service owes is anyone's.
    if windows()
        .current(instance_id)
        .is_some_and(|open| open.id != window_id && open.id != OWED_DENY)
    {
        return Err(ApiError::new(
            409,
            "egress_window_mismatch",
            "a different window is open on this sandbox",
            false,
        ));
    }
    let outcome = turn.deny(facade).map_err(refusal)?;
    let closed = ClosedReport {
        instance_id,
        window_id,
        egress: "denied",
        closed: true,
        changed: outcome.changed,
    };
    Ok(success(200, operation, &closed, None))
}

fn read(instance_id: &InstanceId, operation: &'static str) -> Response {
    let base = windows().base(instance_id);
    let windowed = windows().is_windowed(instance_id);
    let open = windows()
        .current(instance_id)
        .filter(|window| !window.opening && window.id != OWED_DENY);
    let current = match (base, &open) {
        (None, None) => None,
        (_, Some(window)) => Some(Current {
            egress: "internet",
            dns: window.dns,
        }),
        (Some(base), None) => Some(Current {
            egress: base,
            dns: base == "internet",
        }),
    };
    let network = NetworkReport {
        instance_id,
        base: base.map(|egress| Base { egress, windowed }),
        current,
        expires_at: open.as_ref().map(expires_at),
        window_id: open.map(|window| window.id),
    };
    success(200, operation, &network, None)
}

fn report<'a>(instance_id: &'a InstanceId, window: &'a Window, changed: bool) -> WindowReport<'a> {
    WindowReport {
        instance_id,
        window_id: &window.id,
        egress: "internet",
        dns: window.dns,
        changed,
        expires_at: expires_at(window),
    }
}

fn expires_at(window: &Window) -> String {
    iso8601_micros(SystemTime::now() + window.expires.saturating_duration_since(Instant::now()))
}
