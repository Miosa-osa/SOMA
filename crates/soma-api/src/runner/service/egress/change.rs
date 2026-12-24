//! One change of a sandbox's egress: the host is asked, and its answer written down.
//!
//! A change runs on one facade lease, on the blocking pool, holding the sandbox's egress turn
//! (see `turn`). Nothing else writes the window of that sandbox meanwhile, and the change runs to
//! its end whether or not the request that asked for it is still there.

use std::time::Instant;

use serde_json::json;
use soma::InstanceId;
use soma_local::{EgressSetFailure, EgressSetOutcome, EgressSetRequest};

use crate::{
    facade::SandboxFacade,
    runner::{
        ids::SandboxId,
        public_wire::PlatformError,
        windows::{Opening, Window, Windows},
    },
};

use super::wire::{OpenRequest, failure_error, flip_failed};

pub(super) const CLOSED: EgressSetRequest = EgressSetRequest {
    open: false,
    dns: false,
};

/// Asks the host for one change. A deny the host answers with the egress still open is a failed
/// deny, not a done one: every caller records a window as shut when this answers `Ok`.
pub(super) fn flip(
    facade: &mut dyn SandboxFacade,
    instance: &InstanceId,
    request: EgressSetRequest,
) -> Result<EgressSetOutcome, EgressSetFailure> {
    match facade.set_egress(instance, request) {
        Ok(outcome) if outcome.open && !request.open => Err(EgressSetFailure::FlipFailed),
        answered => answered,
    }
}

/// One sandbox's egress, in the hands of the call that holds its turn.
pub(super) struct Change<'a> {
    pub(super) facade: &'a mut dyn SandboxFacade,
    pub(super) windows: &'a Windows,
    pub(super) id: &'a SandboxId,
    pub(super) instance: &'a InstanceId,
}

impl Change<'_> {
    /// Opens the window `wanted` names, and answers it with whether the rules changed.
    ///
    /// A window on record that has run out is shut first, by asking the host to deny, and the
    /// new one is recorded only once the host has confirmed. The sweep would shut it too, but
    /// until it has, the record is of a window that is over: answering `200` from it would tell
    /// the caller its egress is open for a time that has already passed.
    ///
    /// The window is answered as open only when it is still the one on record once the host has
    /// opened it. Anything else, a host that did not open or a record that went meanwhile, as
    /// when the sandbox was destroyed, ends with the host asked to deny before the caller is
    /// told, and with a deny that was not confirmed left on record for the sweep.
    pub(super) fn open(&mut self, wanted: &OpenRequest) -> Result<(Window, bool), PlatformError> {
        if self.windows.lapsed(self.id) {
            // Not confirmed: the window stays recorded, due, until a sweep confirms it.
            self.deny().map_err(failure_error)?;
        }
        // The window's time runs from here, not from when the request began to wait its turn.
        let window = Window {
            id: wanted.window_id.clone(),
            dns: wanted.dns,
            expires: Instant::now() + wanted.ttl,
            opening: false,
        };
        match self.windows.begin_open(self.id, window) {
            Opening::Fresh => {}
            Opening::Already(open) => return Ok((open, false)),
            Opening::InFlight => {
                return Err(PlatformError::new(
                    409,
                    "egress_window_opening",
                    "this window is still being opened; ask again",
                    true,
                ));
            }
            Opening::Conflict(open) => {
                return Err(PlatformError::new(
                    409,
                    "egress_window_open",
                    "another window is open on this sandbox; close it first",
                    false,
                )
                .with_details(json!({"window_id": open.id})));
            }
            // It ran out between the deny above and here: nothing was opened over it.
            Opening::Lapsed(_) => return Err(flip_failed()),
        }
        let asked = EgressSetRequest {
            open: true,
            dns: wanted.dns,
        };
        let failure = match flip(self.facade, self.instance, asked) {
            Ok(outcome) if outcome.open => {
                self.windows.opened(self.id, &wanted.window_id);
                if let Some(open) = self
                    .windows
                    .current(self.id)
                    .filter(|open| open.id == wanted.window_id && !open.opening)
                {
                    return Ok((open, outcome.changed));
                }
                // The host is open and the record is not of this window: there would be
                // nothing to close it, so it is denied like any failed open.
                EgressSetFailure::FlipFailed
            }
            Ok(_) => EgressSetFailure::FlipFailed,
            Err(failure) => failure,
        };
        if self.deny().is_err() {
            self.windows.owe(self.id, &wanted.window_id);
        }
        Err(failure_error(failure))
    }

    /// Closes the window `window_id` names: `Ok` says whether the rules changed.
    ///
    /// A close always asks the host to deny, whatever the runner remembers: it is idempotent, it
    /// flushes tracked flows each time, and a runner that lost its record still shuts the window.
    pub(super) fn close(&mut self, window_id: &str) -> Result<bool, PlatformError> {
        // Another window's id is not this window's to close.
        if let Some(open) = self.windows.current(self.id)
            && open.id != window_id
        {
            return Err(PlatformError::new(
                409,
                "egress_window_mismatch",
                "a different window is open on this sandbox",
                false,
            )
            .with_details(json!({"window_id": open.id})));
        }
        match self.deny() {
            Ok(outcome) => Ok(outcome.changed),
            Err(failure) => {
                // Not confirmed: stays recorded, due now, so the sweep keeps trying.
                self.windows.expire_now(self.id);
                Err(failure_error(failure))
            }
        }
    }

    /// Shuts the window on record when it has run out, and answers whether the sweep is done
    /// with it: `false` is a close the host did not confirm, which a later sweep tries again. A
    /// sandbox that is gone has nothing left to close.
    ///
    /// The sweep listed the window before it had the turn, and an open or a close may have
    /// replaced or shut it since, so it is looked at again here: a window that is not due is
    /// not the sweep's to deny.
    pub(super) fn expire(&mut self) -> bool {
        let due = self
            .windows
            .current(self.id)
            .is_some_and(|window| window.expires <= Instant::now());
        if !due {
            return true;
        }
        match self.deny() {
            Ok(_) => true,
            Err(EgressSetFailure::NotFound) => {
                self.windows.forget(self.id);
                true
            }
            Err(failure) => {
                eprintln!(
                    "soma-api: runner could not close the egress window of {}: {failure:?}",
                    self.id
                );
                false
            }
        }
    }

    /// Asks the host to deny, and forgets the window only when the host confirmed.
    fn deny(&mut self) -> Result<EgressSetOutcome, EgressSetFailure> {
        let outcome = flip(self.facade, self.instance, CLOSED)?;
        self.windows.closed(self.id);
        Ok(outcome)
    }
}
