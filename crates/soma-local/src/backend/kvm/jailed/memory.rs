use soma::BackendFailureKind;
use soma_vmm::control::{Outcome, Request};
use soma_vmm::sandbox::{MemoryError, MemoryLevel, ceiling};

use super::{Jailed, WORKER_SLACK};

impl Jailed {
    /// Asks the worker's memory device to plug `requested` bytes in total, or with `None` reads
    /// its level.
    ///
    /// The inner result is the device's answer. A worker that predates the request refuses its
    /// word, which reads as a machine with no device rather than a broken one.
    pub(in crate::backend::kvm) fn memory(
        &mut self,
        requested: Option<u64>,
    ) -> Result<Result<MemoryLevel, MemoryError>, BackendFailureKind> {
        if !self.is_usable() {
            return Err(BackendFailureKind::Unavailable);
        }
        let request = Request::Memory(self.instance, requested);
        match self.control.ask(&request, ceiling::MEMORY + WORKER_SLACK) {
            Ok(Outcome::Memory(answer)) => Ok(answer),
            Ok(Outcome::Rejected(_)) => Ok(Err(MemoryError::NoDevice)),
            _ => Err(self.poison(BackendFailureKind::GuestFailure)),
        }
    }
}
