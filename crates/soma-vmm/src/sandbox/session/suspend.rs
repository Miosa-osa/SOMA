//! Suspending a session's sandbox (ADR 0034): the guest retires its session and parks, the
//! machine is read into a Suspension's plaintext members, and the machine is released.
//!
//! A refusal changes nothing: a guest below API level 5, a paused or cold-booted machine, a machine
//! that serves a volume or holds or was offered resized memory, and one its target's filesystem may
//! have no room for are answered before the guest is
//! asked to suspend, and the session stays exactly as usable as it was. Anything else
//! ends the session, because after an acknowledged Suspend the guest no longer holds it.

use soma_kvm::x86_64::CaptureOutcome;

use super::super::ceiling;
use super::{Request, Response, Session, SessionError, SuspendTarget};

/// What a suspension request came to.
#[derive(Debug)]
pub enum Suspension {
    /// The machine was read into its members and released; this session has ended.
    Captured(Box<CaptureOutcome>),
    /// Refused with nothing sent; the session is untouched and still usable.
    Refused,
    /// Refused the same way, because the target's filesystem may not hold the members.
    NoRoom,
    /// Refused because one or more extra data volumes are still attached; detach them first.
    ExtraVolumesAttached,
}

impl Session {
    /// Suspends this sandbox into `target`, or reports that it cannot be suspended.
    ///
    /// # Errors
    ///
    /// Returns [`SessionError::Poisoned`] for a session already ended, or the failure that ended
    /// this one during the suspension; the machine is released either way.
    pub fn suspend(&mut self, target: SuspendTarget) -> Result<Suspension, SessionError> {
        if self.poisoned {
            return Err(SessionError::Poisoned);
        }
        // An activation still in flight finishes first, so the thread is in its command loop.
        self.settle()?;
        self.requests
            .send(Request::Suspend(Box::new(target)))
            .map_err(|_| SessionError::Gone)?;
        match self.await_response(ceiling::SUSPEND) {
            // A paused guest cannot retire its session, and was asked nothing: it stays paused.
            Ok(Response::SuspendRefused | Response::GuestPaused) => Ok(Suspension::Refused),
            Ok(Response::SuspendNoRoom) => Ok(Suspension::NoRoom),
            Ok(Response::SuspendExtraVolumesAttached) => Ok(Suspension::ExtraVolumesAttached),
            Ok(Response::Suspended(captured)) => {
                self.poisoned = true;
                self.join();
                Ok(Suspension::Captured(captured))
            }
            Ok(Response::Failed(error)) | Err(error) => Err(self.poison(error)),
            Ok(_) => Err(self.poison(SessionError::Gone)),
        }
    }
}
