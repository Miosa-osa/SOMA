//! Waiting for the owner's next request while watching the guest.
//!
//! Between requests the machine is watched for the guest's own end, a shutdown or restart from
//! inside, which nobody would otherwise notice until the next request timed out against a
//! machine that is no longer there. A request that arrives first is not sent to such a machine.

use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::Duration;

use soma_kvm::x86_64::GuestEnd;

use super::super::session::Request;

/// How often a sandbox waiting for its next request checks whether the guest ended the machine.
const GUEST_END_POLL: Duration = Duration::from_millis(250);

/// What waiting for the next request found.
pub(super) enum Next {
    Request(Request),
    /// The guest had ended the machine when a request that needs it arrived, or when the owner gave
    /// up on it, as it does after a checkpoint that met the end.
    TooLate(GuestEnd),
    GuestEnded(GuestEnd),
    Closed,
}

/// Waits for the next request, asking `guest_end` whether the guest ended the machine.
pub(super) fn next(guest_end: impl Fn() -> Option<GuestEnd>, requests: &Receiver<Request>) -> Next {
    loop {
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
        assert!(matches!(
            next(ended, &requests),
            Next::TooLate(GuestEnd::Reboot)
        ));
        assert!(matches!(
            next(ended, &requests),
            Next::Request(Request::Shutdown)
        ));
        assert!(matches!(
            next(|| None, &requests),
            Next::Request(Request::GetMemory)
        ));
        assert!(matches!(
            next(ended, &requests),
            Next::GuestEnded(GuestEnd::Reboot)
        ));
        drop(sender);
        assert!(matches!(
            next(ended, &requests),
            Next::TooLate(GuestEnd::Reboot)
        ));
        assert!(matches!(next(|| None, &requests), Next::Closed));
    }
}
