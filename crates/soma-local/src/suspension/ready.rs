//! What has to hold before a machine is ended for its Suspension.

use soma::{BackendFailureKind, ManagedFailure};
use soma_hostd::HostProfileDigest;

use super::{
    SuspensionFailure,
    profile::host_profile,
    store::{Suspensions, describe},
};

impl Suspensions {
    /// Checks that a Suspension could be sealed here, before a machine is ended for it, and
    /// answers the processor its header will name.
    ///
    /// The room for it is checked by whoever holds the machine, which can see what its disk holds.
    pub(crate) fn ready(&self) -> Result<HostProfileDigest, SuspensionFailure> {
        self.store()
            .ready()
            .map_err(|error| SuspensionFailure::Store(describe(&error)))?;
        host_profile().map_err(|error| SuspensionFailure::Store(error.to_string()))
    }
}

/// Why the engine suspended nothing: a disk without room is the store's failure.
pub(crate) fn not_suspended(failure: ManagedFailure) -> SuspensionFailure {
    if failure == ManagedFailure::Backend(BackendFailureKind::CapacityExhausted) {
        return SuspensionFailure::Store(
            "the disk may have no room for the suspension; the machine host's log says how much \
             it needs"
                .to_owned(),
        );
    }
    failure.into()
}
