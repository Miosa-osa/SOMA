use soma::BackendFailureKind;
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
