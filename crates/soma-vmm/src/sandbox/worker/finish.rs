//! How a sandbox that reached Ready stopped serving, and how it is released.
//!
//! A guest that acknowledged shutdown is given time to leave `KVM_RUN`.
//! An aborted guest is kicked out immediately.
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
    /// The guest had ended the machine itself when the owner ended the session.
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
    /// The guest did not answer the worker's own request ([`super::wait`]), so its machine ends and
    /// no owner is waiting to be told.
    Silent,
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
        Ok(Ending::Suspended(..)) => {
            let evidence = sandbox.finish(grace);
            log_lost("private disk", evidence.lost_overlay_writes, instance);
            log_lost("volume", evidence.lost_volume_writes, instance);
        }
        Ok(Ending::Aborted) => {
            // The owner is answered once the guest can no longer run, and the release it would
            // otherwise wait on, which is closing the VM and returning its memory, happens after.
            sandbox.halt();
            let _ignored = responses.send(Response::Halted);
            drop(sandbox.finish(grace));
        }
        Ok(Ending::ShutDown | Ending::ReleasedUnasked) => {
            let evidence = sandbox.finish(grace);
            log_lost("volume", evidence.lost_volume_writes, instance);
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
        Ok(Ending::Silent) => {
            let evidence = sandbox.finish(grace);
            super::super::timeline::dump_failure(&hex(instance), &evidence, "silent guest");
            super::super::guest_end::ended(ended.unwrap_or(GuestEnd::Lost));
        }
        Ok(Ending::Failed(error)) | Err(error) => {
            let evidence = sandbox.finish(grace);
            if outcome.is_ok()
                && let Some(end) = end_under_failure(ended, &evidence.vcpus)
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
            | Ending::Silent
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
/// its session, and that is a lost machine, which the failure itself already says.
fn end_under_failure<E>(
    ended: Option<GuestEnd>,
    vcpus: &[Result<GuestExit, E>],
) -> Option<GuestEnd> {
    let mut exits = vcpus.iter().filter_map(|exit| exit.as_ref().ok());
    ended
        .or_else(|| exits.find_map(|exit| exit.guest_end()))
        .filter(|end| *end != GuestEnd::Lost)
}

/// Names to the operator what a guest that left in order could not save.
fn log_lost(disk: &str, writes: u32, instance: [u8; 16]) {
    if writes > 0 {
        let instance = hex(instance);
        eprintln!("soma: the host refused {writes} writes to the {disk} of sandbox {instance}");
    }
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

        // The vCPU that reset the machine need not be the first, and the others are kicked.
        let vcpus = |reset| [Err(()), Ok(GuestExit::Halt), Ok(reset)];
        for (reset, end, expected) in [
            (GuestExit::Reset, GuestEnd::Lost, None),
            (GuestExit::Restart, GuestEnd::Reboot, Some(GuestEnd::Reboot)),
            (
                GuestExit::PowerOff,
                GuestEnd::PowerOff,
                Some(GuestEnd::PowerOff),
            ),
        ] {
            assert_eq!(end_under_failure(None, &vcpus(reset)), expected);
            assert_eq!(end_under_failure(Some(end), &vcpus(reset)[..2]), expected);
        }
        assert_eq!(end_under_failure(None, &vcpus(GuestExit::Halt)), None);
    }
}
