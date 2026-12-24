use soma::BackendFailureKind;
use soma_vmm::FailureKind;
use soma_vmm::control::{Outcome, Request};
use soma_vmm::sandbox::ceiling;

use super::{Jailed, WORKER_SLACK};

impl Jailed {
    pub(in crate::backend::kvm) fn pause(&mut self) -> Result<(), BackendFailureKind> {
        if !self.is_usable() {
            return Err(BackendFailureKind::Unavailable);
        }
        match self.control.ask(
            &Request::Pause(self.instance),
            ceiling::PAUSE + WORKER_SLACK,
        ) {
            Ok(Outcome::Paused(instance)) if instance == self.instance => Ok(()),
            Ok(Outcome::Failure {
                kind: FailureKind::PauseNotTaken,
                ..
            }) => Err(BackendFailureKind::MachineBusy),
            Ok(Outcome::Rejected(_)) => Err(BackendFailureKind::Unsupported),
            _ => Err(self.poison(BackendFailureKind::GuestFailure)),
        }
    }
    pub(in crate::backend::kvm) fn resume(&mut self) -> Result<(), BackendFailureKind> {
        if !self.is_usable() {
            return Err(BackendFailureKind::Unavailable);
        }
        match self.control.ask(
            &Request::Resume(self.instance),
            ceiling::PAUSE + WORKER_SLACK,
        ) {
            Ok(Outcome::Resumed(instance)) if instance == self.instance => Ok(()),
            Ok(Outcome::Rejected(_)) => Err(BackendFailureKind::Unsupported),
            _ => Err(self.poison(BackendFailureKind::GuestFailure)),
        }
    }
}

#[cfg(test)]
mod tests {
    use soma::BackendFailureKind;
    use soma_jail::ControlSocket;

    use super::super::Jailed;

    #[test]
    fn a_pause_the_worker_took_back_keeps_the_handle_and_one_it_cannot_vouch_for_does_not() {
        for (named, read, poisoned) in [
            ("PauseNotTaken", BackendFailureKind::MachineBusy, false),
            ("PauseFailed", BackendFailureKind::GuestFailure, true),
        ] {
            let (supervisor, far) = ControlSocket::pair().expect("pair");
            let mut jailed = Jailed::for_test(supervisor);
            // The answer waits in the socket until the supervisor has asked.
            let worker = ControlSocket::adopt(far);
            worker
                .send(&format!(
                    "failure kind={named} phase=Pause recovery=DoNotRetry \
                     cleanup=NotRequired milestones=none"
                ))
                .expect("send");
            assert_eq!(jailed.pause(), Err(read), "{named}");
            assert_eq!(jailed.poisoned, poisoned, "{named}");
        }
    }
}
