//! The one request the worker sends its guest on its own, and the pause and resume it needs.
//!
//! [`super::wait`] says when it is due and why. A guest that is merely slow must not lose its
//! machine to it: the exchange has [`OWN_EXCHANGE`], and a guest that could not be paused again
//! runs on until a later attempt succeeds.

use std::time::{Duration, Instant};

use soma_guest::RepairedHostControl;
use soma_kvm::x86_64::SandboxMachine;

use super::super::ceiling::{OWN_EXCHANGE, PAUSE_GRACE};
use super::super::identity::fresh16;
use super::super::io::HostIo;
use super::super::session::{Response, SessionError};
use super::files;
use super::wait::GUEST_REQUEST_INTERVAL;

/// How long the owner's requests go first after an attempt to pause the guest again failed.
const PAUSE_AGAIN_AFTER: Duration = Duration::from_secs(5);

/// When the worker's own request is due, and whether the last one still owes the owner a pause.
pub(super) struct OwnRequest {
    due: Instant,
    owes_pause: bool,
}

impl OwnRequest {
    pub(super) fn new() -> Self {
        Self {
            due: Instant::now() + GUEST_REQUEST_INTERVAL,
            owes_pause: false,
        }
    }

    pub(super) const fn due(&self) -> Instant {
        self.due
    }

    /// Whether the owner left the machine paused, although it may still run for this request.
    pub(super) const fn left_paused(&self, paused: bool) -> bool {
        paused || self.owes_pause
    }

    /// Records that the owner resumed the machine, which takes back a pause that is owed.
    pub(super) const fn settled_by_owner(&mut self) {
        self.owes_pause = false;
    }

    /// Answers the owner's pause after one attempt, which says whether the machine stopped.
    ///
    /// A guest that is owed a pause already is the owner's paused guest, so a failed attempt at it
    /// is no news: it stays owed. Any other guest runs on, and its owner may ask again.
    pub(super) const fn answer_pause(&mut self, stopped: bool) -> Response {
        if stopped {
            self.owes_pause = false;
        }
        if stopped || self.owes_pause {
            Response::Paused
        } else {
            Response::StillRunning
        }
    }

    /// Sends the guest the request, so that it never waits as long as its limit, or makes the next
    /// attempt at the pause that an earlier request owes.
    ///
    /// The request is the API level probe: an ordinary read every agent answers, from memory in
    /// all but the oldest, and one no owner sees. A paused guest is run for the one answer and
    /// paused again: its clock goes on while it is paused, so it would otherwise end itself when
    /// it is resumed.
    ///
    /// An error is a guest that stopped, closed its session or stayed silent for the whole
    /// exchange, or a machine that can no longer be run or paused.
    pub(super) fn serve<'a>(
        &mut self,
        machine: &SandboxMachine,
        mut repaired: RepairedHostControl<HostIo<'a>>,
    ) -> Result<RepairedHostControl<HostIo<'a>>, SessionError> {
        if !self.owes_pause {
            let paused = machine.is_paused();
            if paused {
                resume(machine)?;
            }
            let nonce = files::nonce_text(&fresh16());
            (repaired, _) = repaired
                .probe_guest_api_within(nonce.as_bytes(), OWN_EXCHANGE)
                .map_err(|_| SessionError::File)?;
            self.owes_pause = paused;
        }
        self.settle_pause(|| pause(machine))?;
        Ok(repaired)
    }

    /// Makes one attempt at a pause that is owed, and decides when the worker is due again.
    fn settle_pause(
        &mut self,
        attempt: impl FnOnce() -> Result<bool, SessionError>,
    ) -> Result<(), SessionError> {
        if self.owes_pause {
            self.owes_pause = !attempt()?;
        }
        let next = if self.owes_pause {
            PAUSE_AGAIN_AFTER
        } else {
            GUEST_REQUEST_INTERVAL
        };
        self.due = Instant::now() + next;
        Ok(())
    }
}

/// Makes one attempt at a pause; `false` is a vCPU, or a disk request on the host, that did not end
/// in time, and a guest that runs on.
pub(super) fn pause(machine: &SandboxMachine) -> Result<bool, SessionError> {
    machine
        .try_pause(PAUSE_GRACE)
        .map_err(|_| SessionError::Pause)
}

pub(super) fn resume(machine: &SandboxMachine) -> Result<(), SessionError> {
    machine.resume().map_err(|error| {
        eprintln!("soma-vmm: resident resume failed: {error}");
        SessionError::Resume
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The pause used to abort the worker, and the sandbox with it, when a vCPU was slow to leave.
    #[test]
    fn a_guest_that_could_not_be_paused_again_stays_the_owners_paused_guest_until_it_is() {
        let mut own = OwnRequest::new();
        own.owes_pause = true;
        own.settle_pause(|| Ok(false)).expect("the machine runs on");
        assert!(own.left_paused(false), "its requests are still refused");
        assert!(own.due() <= Instant::now() + PAUSE_AGAIN_AFTER);

        own.settle_pause(|| Ok(true)).expect("paused");
        assert!(!own.left_paused(false));
        assert!(own.due() > Instant::now() + GUEST_REQUEST_INTERVAL / 2);

        own.settle_pause(|| unreachable!("a running guest is not paused"))
            .expect("nothing is owed");
        own.owes_pause = true;
        assert!(matches!(own.answer_pause(false), Response::Paused));
        assert!(own.left_paused(false), "it is still owed");
        own.settled_by_owner();
        assert!(!own.left_paused(false), "a resume by the owner stands");

        // One nobody had paused runs on, and its owner is told so.
        assert!(matches!(own.answer_pause(false), Response::StillRunning));
        assert!(!own.left_paused(false));
    }
}
