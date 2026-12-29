//! What has to hold before a machine is ended for its Suspension.

use soma::{BackendFailureKind, ManagedFailure, TerminalStatus};
use soma_hostd::{HostProfileDigest, volume::placement::on_volatile_mount};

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
        self.check_disk()?;
        self.check_key_file()?;
        self.store()
            .ready()
            .map_err(|error| SuspensionFailure::Store(describe(&error)))?;
        self.check_key_is_private()?;
        if let Ok(mounts) = std::fs::read_to_string("/proc/self/mounts")
            && let Some(warning) = self.lost_at_a_reboot(&mounts)
        {
            eprintln!("soma: {warning}");
        }
        host_profile().map_err(|error| SuspensionFailure::Store(error.to_string()))
    }

    /// What the operator has to know of a store that is in memory by the mount table `mounts`.
    ///
    /// It is not refused: what is suspended there resumes for as long as the host stays up.
    pub(super) fn lost_at_a_reboot(&self, mounts: &str) -> Option<String> {
        let store = self.root.canonicalize().ok()?;
        on_volatile_mount(mounts, &store).then(|| {
            format!(
                "the suspension store {} is in memory, so a reboot of this host destroys every \
                 suspended sandbox; keep the state root on a disk",
                store.display()
            )
        })
    }
}

/// Why the engine recorded no suspension: a disk without room is the store's failure, and a machine
/// that was read and whose end was not recorded has ended all the same.
pub(crate) fn not_suspended(failure: ManagedFailure) -> SuspensionFailure {
    if failure == ManagedFailure::Backend(BackendFailureKind::CapacityExhausted) {
        return SuspensionFailure::Store(
            "the disk may have no room for the suspension; the machine host's log says how much \
             it needs"
                .to_owned(),
        );
    }
    if let ManagedFailure::Operation(failed) = &failure
        && failed.receipt().terminal_status() == &TerminalStatus::Suspended
    {
        return SuspensionFailure::Unsealed(
            "the machine was read and released, and the state store did not record its end"
                .to_owned(),
        );
    }
    failure.into()
}
