//! How a sandbox that reached Ready stopped serving, and how it is released.
//!
//! A guest that acknowledged shutdown is given time to leave `KVM_RUN`.
//! An aborted guest is kicked out immediately, and a paused guest has already left.
//! This is the only place that knows both the outcome and the machine it must finish.

use std::sync::mpsc::Sender;
use std::time::Duration;

use soma_kvm::x86_64::{GuestEnd, GuestExit, SandboxMachine, SuspendAdmission};

use super::super::session::{EXIT_GRACE, Response, SessionError};

/// How a sandbox that reached Ready stopped serving its owner.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Ending {
    /// The guest acknowledged a shutdown and is leaving `KVM_RUN` on its own.
    ShutDown,
    /// The guest was paused, or had ended the machine itself, when the owner ended the session.
    ReleasedUnasked,
    /// The owner abandoned the guest without asking it, so nothing waits for it to leave.
    Aborted,
    /// The guest acknowledged Suspend and is parked; the machine is read into the target and then
    /// released by the caller, which alone holds it mutably.
    Suspended(Box<super::super::session::SuspendTarget>, SuspendAdmission),
    /// The guest ended the machine itself, shut down or restarted from inside.
    GuestEnded(GuestEnd),
    /// The guest had ended the machine before the owner's request could be served, and the owner is
    /// still to be answered.
    GuestLeft(GuestEnd),
    /// An operation of the Ready machine failed, which ends it.
    ///
    /// A guest cut off by a broken exchange resets its machine itself, so a reset here is the
    /// guest's own end only when it was asked for from inside ([`end_under_failure`]).
    Failed(SessionError),
}

/// Finishes the machine and reports its evidence, or the failure that ended it.
///
/// An aborted machine is halted and its owner answered before it is finished, so the owner
/// does not wait for the release. An aborted guest is given no exit grace: finishing with a zero deadline kicks the vCPU out of
/// `KVM_RUN` at once, where a guest that acknowledged shutdown is waited on to leave by itself.
pub fn report(
    mut sandbox: SandboxMachine,
    outcome: &Result<Ending, SessionError>,
    responses: &Sender<Response>,
    instance: [u8; 16],
) {
    let ended = sandbox.guest_end();
    let grace = exit_grace(outcome, ended);
    match outcome {
        // The machine was paused and read, and the owner already has the Suspension's members;
        // only the release is left, and nobody waits on it.
        Ok(Ending::Suspended(..)) => drop(sandbox.finish(grace)),
        Ok(Ending::Aborted) => {
            // The owner is answered once the guest can no longer run, and the release it would
            // otherwise wait on, which is closing the VM and returning its memory, happens after.
            sandbox.halt();
            let _ignored = responses.send(Response::Halted);
            drop(sandbox.finish(grace));
        }
        Ok(Ending::ShutDown | Ending::ReleasedUnasked) => {
            let evidence = sandbox.finish(grace);
            let _ignored = responses.send(Response::Finished(Box::new(evidence)));
        }
        Ok(Ending::GuestEnded(end)) => {
            drop(sandbox.finish(grace));
            super::super::guest_end::ended(*end);
        }
        Ok(Ending::GuestLeft(end)) => {
            drop(sandbox.finish(grace));
            // Before the owner is answered, so a worker that leaves on this failure exits as the
            // guest ended it and its host starts a rebooted guest again.
            super::super::guest_end::observed(*end);
            let _ignored = responses.send(Response::Failed(SessionError::Gone));
        }
        Ok(Ending::Failed(error)) | Err(error) => {
            let evidence = sandbox.finish(grace);
            if outcome.is_ok()
                && let Some(end) = end_under_failure(ended, &evidence.vcpus, &evidence.serial)
            {
                super::super::guest_end::observed(end);
            }
            // A failed sandbox never reaches cleanup, so this is the only chance to keep what it
            // recorded. The caller still receives the same typed failure.
            super::super::timeline::dump_failure(&hex(instance), &evidence, &format!("{error:?}"));
            let _ignored = responses.send(Response::Failed(*error));
        }
    }
}

/// How long a finishing machine waits for its vCPU to leave `KVM_RUN` on its own.
///
/// Only a guest that was asked to leave is waited on. An aborted one was never asked, so waiting
/// would spend the whole grace on a guest idling in its command loop before the kick ended it.
/// A guest that already ended the machine has nothing left to wait for either.
const fn exit_grace(outcome: &Result<Ending, SessionError>, ended: Option<GuestEnd>) -> Duration {
    match outcome {
        Ok(Ending::Failed(_)) if ended.is_some() => Duration::ZERO,
        Ok(
            Ending::Aborted
            | Ending::ReleasedUnasked
            | Ending::Suspended(..)
            | Ending::GuestEnded(_)
            | Ending::GuestLeft(_),
        ) => Duration::ZERO,
        Ok(Ending::ShutDown | Ending::Failed(_)) | Err(_) => EXIT_GRACE,
    }
}

/// How the guest itself ended a machine whose operation failed, seen before the machine was
/// finished or while it left.
///
/// The agent resets the machine too, when the host's broken exchange or a fault of its own ends
/// its session, and that is a lost machine. So a reset counts as a restart only when `console`
/// shows that one was asked for inside the guest. A power-off is already told by its own line.
fn end_under_failure<E>(
    ended: Option<GuestEnd>,
    vcpus: &[Result<GuestExit, E>],
    console: &[u8],
) -> Option<GuestEnd> {
    let mut exits = vcpus.iter().filter_map(|exit| exit.as_ref().ok());
    ended
        .or_else(|| exits.find_map(|exit| exit.guest_end()))
        .filter(|end| *end == GuestEnd::PowerOff || restart_requested(console))
}

/// Whether the agent's line for a restart asked for from inside is among the console's last ones.
fn restart_requested(console: &[u8]) -> bool {
    const TAIL: usize = 4096;
    console[console.len().saturating_sub(TAIL)..]
        .split(|byte| *byte == b'\n')
        .map(|line| line.strip_suffix(b"\r").unwrap_or(line))
        .any(|line| {
            soma_guest::RESTART_REQUEST_LINES
                .iter()
                .any(|asked| line == asked.as_bytes())
        })
}

/// The Instance identity as the lowercase hexadecimal the receipt reports.
fn hex(instance: [u8; 16]) -> String {
    use std::fmt::Write as _;
    instance
        .iter()
        .fold(String::with_capacity(32), |mut out, byte| {
            let _ignored = write!(out, "{byte:02x}");
            out
        })
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use soma_kvm::x86_64::{GuestEnd, GuestExit};

    use super::{EXIT_GRACE, Ending, SessionError, end_under_failure, exit_grace};

    #[test]
    fn an_aborted_machine_is_kicked_at_once() {
        assert_eq!(exit_grace(&Ok(Ending::Aborted), None), Duration::ZERO);
    }

    #[test]
    fn a_guest_asked_to_leave_and_a_failed_session_keep_the_exit_grace() {
        assert_eq!(exit_grace(&Ok(Ending::ShutDown), None), EXIT_GRACE);
        assert_eq!(exit_grace(&Err(SessionError::Execute), None), EXIT_GRACE);
    }

    #[test]
    fn only_a_restart_asked_for_inside_the_guest_is_its_own_end_after_a_failure() {
        let failed = Ok(Ending::Failed(SessionError::Execute));
        assert_eq!(exit_grace(&failed, None), EXIT_GRACE);
        assert_eq!(exit_grace(&failed, Some(GuestEnd::Reboot)), Duration::ZERO);

        let cut_off =
            b"soma-guest-agent: ready\r\nsoma-guest-agent: poisoned by Control after []\r\n";
        let asked =
            b"soma-guest-agent: guest requested Restart\r\n[ 9.1] reboot: Restarting system\r\n";
        // The vCPU that reset the machine need not be the first, and the others are kicked.
        let vcpus = [Err(()), Ok(GuestExit::Halt), Ok(GuestExit::Reset)];
        let reboot = Some(GuestEnd::Reboot);
        for (ended, vcpus) in [(None, &vcpus[..]), (reboot, &vcpus[..2])] {
            assert_eq!(end_under_failure(ended, vcpus, cut_off), None);
            assert_eq!(end_under_failure(ended, vcpus, asked), reboot);
        }
        assert_eq!(end_under_failure(None, &vcpus[..2], asked), None);
        assert_eq!(
            end_under_failure(Some(GuestEnd::PowerOff), &vcpus, cut_off),
            Some(GuestEnd::PowerOff)
        );
    }
}
