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

/// How long a guest whose owner is gone, or destroys it by force, has to flush and leave.
///
/// Nobody asked for what it holds to be kept, and whoever ended the session waits for the machine,
/// so this is far shorter than the time a stop gives.
const ABANDONED_SHUTDOWN: Duration = Duration::from_secs(5);

/// What waiting for the next request found.
pub(super) enum Next {
    Request(Request),
    /// The guest had ended the machine when a request that needs it arrived, or when the owner gave
    /// up on it, as it does after a checkpoint that met the end.
    TooLate(GuestEnd),
    GuestEnded(GuestEnd),
    /// The worker's own request to the guest is due.
    GuestDue,
    /// The guest is to shut down, and has this long to answer: the owner asked for a stop, or
    /// dropped the session, which is an ordinary end too.
    Shutdown(Duration),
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
            Ok(Request::Shutdown(within)) => return Next::Shutdown(within),
            Ok(request @ Request::Abort) => return Next::Request(request),
            Ok(request) => return guest_end().map_or(Next::Request(request), Next::TooLate),
            Err(RecvTimeoutError::Timeout) => {
                if let Some(end) = guest_end() {
                    return Next::GuestEnded(end);
                }
            }
            Err(RecvTimeoutError::Disconnected) => {
                return guest_end().map_or(Next::Shutdown(ABANDONED_SHUTDOWN), Next::TooLate);
            }
        }
    }
}

/// Whether a paused machine refuses `request`: only pause, resume, the ends and a read of the
/// memory device, which the guest has no part in, reach it.
pub(super) fn refused_while_paused(paused: bool, request: &Request) -> bool {
    paused
        && !matches!(
            request,
            Request::Pause | Request::Resume | Request::Abort | Request::GetMemory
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
    fn a_paused_machine_tells_its_memory_and_does_not_change_it() {
        assert!(!refused_while_paused(true, &Request::GetMemory));
        assert!(refused_while_paused(true, &Request::SetRequestedMemory(0)));
    }

    #[test]
    fn a_request_to_a_guest_that_ended_is_not_sent_to_it() {
        let (sender, requests) = std::sync::mpsc::channel();
        for request in [
            Request::GetMemory,
            Request::Shutdown(ABANDONED_SHUTDOWN),
            Request::GetMemory,
        ] {
            sender.send(request).expect("queued");
        }
        let ended = || Some(GuestEnd::Reboot);
        let later = Instant::now() + GUEST_REQUEST_INTERVAL;
        assert!(matches!(
            next(ended, later, &requests),
            Next::TooLate(GuestEnd::Reboot)
        ));
        assert!(matches!(next(ended, later, &requests), Next::Shutdown(_)));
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
        assert!(matches!(next(|| None, later, &requests), Next::Shutdown(_)));
    }

    /// A stop gave its guest five seconds, and one that was slow to flush lost what it held.
    #[test]
    fn a_stop_waits_for_the_flush_and_a_dropped_session_does_not() {
        use soma_guest::FLUSH_BUDGET;

        let (sender, requests) = std::sync::mpsc::channel();
        let later = Instant::now() + GUEST_REQUEST_INTERVAL;
        sender
            .send(Request::Shutdown(FLUSH_BUDGET))
            .expect("queued");
        assert!(matches!(
            next(|| None, later, &requests),
            Next::Shutdown(FLUSH_BUDGET)
        ));
        drop(sender);
        assert!(matches!(
            next(|| None, later, &requests),
            Next::Shutdown(ABANDONED_SHUTDOWN)
        ));
    }

    #[test]
    fn a_guest_nobody_uses_is_asked_well_within_its_limit_and_before_the_owner() {
        const AGENT_LIMIT: Duration = Duration::from_hours(24);
        const LONGEST_REQUEST: Duration = soma_guest::FILE_WORK_BUDGET;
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
