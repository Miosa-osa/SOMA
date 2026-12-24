//! Opening and closing the egress of a windowed sandbox.
//!
//! A windowed sandbox is created denied and holds a broker bundle, so a caller can open the public
//! internet for one call and shut it again. The guarantees here are the ones a caller leans on to
//! run untrusted work behind it:
//!
//! - An open answers only after the broker has put the rules in force.
//! - A window that has run out is never answered as open: it is denied first, then opened anew.
//! - A failed open leaves the sandbox denied, and says so by closing again before it answers.
//! - When a window runs out this runner asks the host to deny, whether or not the caller
//!   returns, and holds the window on record until the host has confirmed. The runner's part is
//!   the asking: how soon a machine's host that is running a command shuts the window is the
//!   host's, and ADR 0096 says what it is.
//! - A close that is not confirmed is retried by the sweep, and is reported as a failure, never
//!   as done.
//!
//! An open, a close and the sweep each take the sandbox's egress turn (see `turn`), so the host
//! is never asked for two changes of one sandbox at once and no answer is recorded over another's.
//! An open and a close ask the machine's host, which may be busy with a command, while holding a
//! facade, so each takes one of its sandbox's places and one of its tenant's first.

use std::sync::Arc;

use serde_json::json;

use crate::{
    admission::TurnUse,
    runner::{keys::Principal, public_wire::PlatformError, windows::valid_window_id},
};

use super::{Runner, RunnerResponse, Timing, outcome};

mod change;
mod read;
mod recovery;
mod sweep;
mod turn;
mod wire;

use change::Change;
pub(super) use sweep::Closing;
pub(super) use turn::EgressTurns;
use wire::{json_body, not_windowed, parse_open, window_body};

impl Runner {
    /// `POST /api/v1/sandboxes/{id}/network/egress`
    pub(super) async fn open_egress(
        &self,
        principal: &Principal,
        raw_id: &str,
        body: &[u8],
        timing: &mut Timing,
    ) -> RunnerResponse {
        let wanted = match parse_open(body) {
            Ok(wanted) => wanted,
            Err(error) => return RunnerResponse::platform(&error),
        };
        let (id, instance, held) = match self.egress_target(principal, raw_id, timing).await {
            Ok(target) => target,
            Err(response) => return *response,
        };
        if !self.windows.is_windowed(&id) {
            return RunnerResponse::platform(&not_windowed());
        }
        let backend = match self.admitted_holding(principal, held, &instance, TurnUse::Work) {
            Ok(backend) => backend,
            Err(refused) => return *refused,
        };
        let turn = self.egress_turns.take(&id).await;
        let (windows, sandbox) = (Arc::clone(&self.windows), id.clone());
        let opened = backend
            .call(move |facade| {
                let _turn = turn;
                Change {
                    facade,
                    windows: &windows,
                    id: &sandbox,
                    instance: &instance,
                }
                .open(&wanted)
            })
            .await;
        match opened {
            Ok((Ok((window, changed)), call)) => {
                timing.call = call;
                RunnerResponse::new(200, window_body(&id, &window, changed))
            }
            Ok((Err(refused), call)) => {
                timing.call = call;
                RunnerResponse::platform(&refused)
            }
            // No facade was leased, so the host was asked nothing and nothing was recorded.
            Err(_busy) => RunnerResponse::runtime_busy(),
        }
    }

    /// `DELETE /api/v1/sandboxes/{id}/network/egress/{window_id}`
    ///
    /// A close always asks the host to deny, whatever the runner remembers. One that cannot be
    /// asked at all, for want of a place or a facade, leaves the caller's window due now: the
    /// caller is told to ask again, and the sweep shuts the window whether or not it does.
    pub(super) async fn close_egress(
        &self,
        principal: &Principal,
        raw_id: &str,
        window_id: &str,
        timing: &mut Timing,
    ) -> RunnerResponse {
        if !valid_window_id(window_id) {
            return RunnerResponse::platform(&PlatformError::invalid_param(
                "window_id",
                "window_id must be 1 to 64 letters, digits, '-', '_' or '.'",
            ));
        }
        let (id, instance, held) = match self.egress_target(principal, raw_id, timing).await {
            Ok(target) => target,
            Err(response) => return *response,
        };
        let backend = match self.admitted_holding(principal, held, &instance, TurnUse::Work) {
            Ok(backend) => backend,
            Err(refused) => {
                self.windows.close_owed(&id, window_id);
                return *refused;
            }
        };
        let turn = self.egress_turns.take(&id).await;
        let (windows, sandbox, named) =
            (Arc::clone(&self.windows), id.clone(), window_id.to_owned());
        let closed = backend
            .call(move |facade| {
                let _turn = turn;
                Change {
                    facade,
                    windows: &windows,
                    id: &sandbox,
                    instance: &instance,
                }
                .close(&named)
            })
            .await;
        match closed {
            Ok((Ok(changed), call)) => {
                timing.call = call;
                RunnerResponse::new(
                    200,
                    json_body(&json!({
                        "sandbox_id": id.as_str(),
                        "window_id": window_id,
                        "egress": "denied",
                        "closed": true,
                        "changed": changed,
                    })),
                )
            }
            Ok((Err(refused), call)) => {
                timing.call = call;
                RunnerResponse::platform(&refused)
            }
            Err(_busy) => {
                self.windows.close_owed(&id, window_id);
                RunnerResponse::runtime_busy()
            }
        }
    }
}
