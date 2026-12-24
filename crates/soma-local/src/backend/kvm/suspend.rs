//! Suspending an Instance on the KVM backend (ADR 0034): whichever process holds the machine
//! has the guest retire its session, reads the machine into the staging directory, and releases
//! it. The engine cleans up what is left (the network lease, the host process) afterwards.

use std::path::PathBuf;

use soma::{BackendFailure, BackendFailureKind, InstanceId, SuspendObservation, SuspendRequest};

use super::KvmBackend;
use super::host::{self, HostFailure};

impl KvmBackend {
    /// Suspends one exact Instance into `request`'s staging directory.
    ///
    /// # Errors
    ///
    /// Returns a typed backend failure when the suspension started and did not finish, and
    /// `CapacityExhausted` or `MachineBusy` when it was not started.
    pub(in crate::backend) fn suspend(
        &mut self,
        request: SuspendRequest<'_>,
    ) -> Result<SuspendObservation, BackendFailure> {
        let operation = request.operation_id();
        let instance = request.instance_id().clone();
        let staging = request.staging().to_path_buf();
        let outcome = match self.hosted_directory() {
            None => request
                .begin()
                .and_then(|()| self.suspend_resident(&instance, staging)),
            Some(directory) => {
                match host::suspend(&directory, &instance, staging, &|| request.begin()) {
                    Ok(suspended) => Ok(suspended),
                    Err(failure @ HostFailure::Absent) => Err(Self::host_kind(failure)),
                    Err(HostFailure::Refused(kind)) => Err(kind),
                }
            }
        };
        match outcome {
            Ok(true) => Ok(SuspendObservation::Suspended),
            Ok(false) => Ok(SuspendObservation::Refused),
            Err(kind) => Err(self.fail(operation, kind)),
        }
    }

    /// Suspends a machine this process drives; `false` is a refusal with nothing done.
    ///
    /// # Errors
    ///
    /// Returns `CapacityExhausted` with nothing done when the disk may have no room for the
    /// Suspension, and any other kind when the suspension started and did not finish.
    pub(in crate::backend::kvm) fn suspend_resident(
        &mut self,
        instance: &InstanceId,
        staging: PathBuf,
    ) -> Result<bool, BackendFailureKind> {
        let absent = self.absent_kind(instance);
        let Some(live) = self.live_for(instance) else {
            return Err(absent);
        };
        unless_windowed(live.windowed, || live.held.suspend(staging))
    }
}

/// Reads a machine, unless it was launched with an egress a window can open.
///
/// A Suspension does not say so, and what resumed from it could never open one, so the machine is
/// refused and runs on, as a checkpoint launch refuses a window.
fn unless_windowed(
    windowed: bool,
    read: impl FnOnce() -> Result<bool, BackendFailureKind>,
) -> Result<bool, BackendFailureKind> {
    if windowed { Ok(false) } else { read() }
}

#[cfg(test)]
mod tests {
    use super::unless_windowed;

    #[test]
    fn a_windowed_machine_is_refused_before_it_is_read() {
        assert_eq!(unless_windowed(true, || panic!("read")), Ok(false));
        assert_eq!(unless_windowed(false, || Ok(true)), Ok(true));
    }
}
