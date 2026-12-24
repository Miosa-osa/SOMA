//! Waiting for the owner's next request while watching the guest.
//!
//! The guest agent of an existing Generation ends its session, and with it the machine, when 24
//! hours pass without a request, and nothing else reaches a sandbox that is only used through its
//! own ports. So the worker asks one of its own every [`GUEST_REQUEST_INTERVAL`], whatever the owner
//! does, which is why this is a schedule and not a measure of idleness.
//!
//! Between requests the machine is watched for the guest's own end, a shutdown or restart from
//! inside, which nobody would otherwise notice until the next request timed out against a
//! machine that is no longer there. A request that arrives first is not sent to such a machine.

use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use soma_kvm::x86_64::GuestEnd;

use super::super::session::Request;

/// How often a sandbox waiting for its next request checks whether the guest ended the machine.
const GUEST_END_POLL: Duration = Duration::from_millis(250);

/// How often the worker sends its guest a request of its own.
///
/// It and the longest a guest spends on one request are together far below the 24 hours of the agent.
pub(super) const GUEST_REQUEST_INTERVAL: Duration = Duration::from_hours(6);

/// What waiting for the next request found.
pub(super) enum Next {
    Request(Request),
    /// The guest had ended the machine when a request that needs it arrived, or when the owner gave
    /// up on it, as it does after a checkpoint that met the end.
    TooLate(GuestEnd),
    GuestEnded(GuestEnd),
    /// The worker's own request to the guest is due.
    GuestDue,
    Closed,
}

/// Waits for the next request, asking `guest_end` whether the guest ended the machine, until the
/// worker's own request is `due`.
///
/// That one goes first: requests that never reach the guest could otherwise put it off for ever.
pub(super) fn next(
    guest_end: impl Fn() -> Option<GuestEnd>,
    due: Instant,
    requests: &Receiver<Request>,
) -> Next {
    loop {
        if Instant::now() >= due && guest_end().is_none() {
            return Next::GuestDue;
        }
        match requests.recv_timeout(GUEST_END_POLL) {
            // Ending a machine that already ended is still the owner's to have answered.
            Ok(request @ (Request::Shutdown | Request::Abort)) => return Next::Request(request),
            Ok(request) => return guest_end().map_or(Next::Request(request), Next::TooLate),
            Err(RecvTimeoutError::Timeout) => {
                if let Some(end) = guest_end() {
                    return Next::GuestEnded(end);
                }
            }
            Err(RecvTimeoutError::Disconnected) => {
                return guest_end().map_or(Next::Closed, Next::TooLate);
            }
        }
    }
}

/// Whether a paused machine refuses `request`: only pause, resume and the two ends reach it.
pub(super) fn refused_while_paused(paused: bool, request: &Request) -> bool {
    paused
        && !matches!(
            request,
            Request::Pause | Request::Resume | Request::Shutdown | Request::Abort
        )
}

#[cfg(test)]
mod tests {
    use super::super::super::session::SuspendTarget;
    use super::*;

    #[test]
    fn a_suspend_never_reaches_a_paused_guest() {
        let suspend = Request::Suspend(Box::new(SuspendTarget {
            directory: std::path::PathBuf::new(),
            available_bytes: 0,
        }));
        assert!(refused_while_paused(true, &suspend));
        assert!(!refused_while_paused(false, &suspend));
        assert!(!refused_while_paused(true, &Request::Resume));
    }

    #[test]
    fn a_request_to_a_guest_that_ended_is_not_sent_to_it() {
        let (sender, requests) = std::sync::mpsc::channel();
        for request in [Request::GetMemory, Request::Shutdown, Request::GetMemory] {
            sender.send(request).expect("queued");
        }
        let ended = || Some(GuestEnd::Reboot);
        let later = Instant::now() + GUEST_REQUEST_INTERVAL;
        assert!(matches!(
            next(ended, later, &requests),
            Next::TooLate(GuestEnd::Reboot)
        ));
        assert!(matches!(
            next(ended, later, &requests),
            Next::Request(Request::Shutdown)
        ));
        assert!(matches!(
            next(|| None, later, &requests),
            Next::Request(Request::GetMemory)
        ));
        assert!(matches!(
            next(ended, later, &requests),
            Next::GuestEnded(GuestEnd::Reboot)
        ));
        drop(sender);
        assert!(matches!(
            next(ended, later, &requests),
            Next::TooLate(GuestEnd::Reboot)
        ));
        assert!(matches!(next(|| None, later, &requests), Next::Closed));
    }

    #[test]
    fn a_guest_nobody_uses_is_asked_well_within_its_limit_and_before_the_owner() {
        const AGENT_LIMIT: Duration = Duration::from_hours(24);
        const LONGEST_REQUEST: Duration = soma_guest::RECURSIVE_REMOVE_BUDGET;
        assert!((GUEST_REQUEST_INTERVAL + LONGEST_REQUEST) * 3 < AGENT_LIMIT);

        let (sender, requests) = std::sync::mpsc::channel();
        sender.send(Request::GetMemory).expect("queued");
        let due = Instant::now();
        assert!(matches!(next(|| None, due, &requests), Next::GuestDue));
        assert!(matches!(
            next(|| Some(GuestEnd::Lost), due, &requests),
            Next::TooLate(GuestEnd::Lost)
        ));
    }
}
