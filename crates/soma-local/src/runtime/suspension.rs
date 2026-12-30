//! Suspending and resuming managed Machines (ADR 0034), and reading the host's capacity.
//!
//! The store lives on the KVM host only; elsewhere a suspension is refused as unsupported and the
//! Instance keeps running.

use soma::MachineLaunch;

use super::LocalRuntime;
use crate::{ResumeRequest, SuspendRequest, Suspended, SuspensionFailure};

impl LocalRuntime {
    /// Reads one managed Machine into a sealed Suspension and ends it (ADR 0034).
    ///
    /// # Errors
    ///
    /// Returns [`SuspensionFailure::Managed`] with `Backend(Unsupported)` when the Machine cannot
    /// be suspended, in which case it keeps running; any other failure after the read began has
    /// ended it.
    pub fn suspend_machine(
        &mut self,
        request: &SuspendRequest,
    ) -> Result<Suspended, SuspensionFailure> {
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        return self.suspend_here(request);
        #[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
        {
            let _ = request;
            Err(crate::suspension::unsupported())
        }
    }

    /// Resumes a Suspension as a new managed Machine, then destroys the Suspension.
    ///
    /// # Errors
    ///
    /// Returns the typed failure; the Suspension is kept whenever no Machine resumed from it. A
    /// Suspension another caller is resuming or discarding answers `Backend(ResourceConflict)`.
    pub fn resume_suspension(
        &mut self,
        request: &ResumeRequest,
    ) -> Result<MachineLaunch, SuspensionFailure> {
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        return self.resume_here(request);
        #[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
        {
            let _ = request;
            Err(crate::suspension::unsupported())
        }
    }

    /// What the resume `operation` of a Suspension came to, so that it can be sent again.
    ///
    /// It is remembered for a day after it spent the Suspension, for the last thousand or so. The
    /// caller compares the tenant before it tells anyone anything of it.
    ///
    /// # Errors
    ///
    /// Returns the failure to read the suspension store or the Instance's record.
    pub fn earlier_resume(
        &mut self,
        suspension_id: &str,
        operation: &soma::OperationId,
    ) -> Result<Option<crate::EarlierResume>, SuspensionFailure> {
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        return self.earlier_resume_here(suspension_id, operation);
        #[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
        {
            let _ = (suspension_id, operation);
            Ok(None)
        }
    }

    /// The tenant a Suspension was sealed for.
    ///
    /// # Errors
    ///
    /// Returns [`SuspensionFailure::Unknown`] when no Suspension of that identity is held here, or
    /// the store's failure to read it.
    pub fn suspension_tenant(&self, suspension_id: &str) -> Result<String, SuspensionFailure> {
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        return crate::suspension::Suspensions::at(&self.state_root)
            .header(suspension_id)
            .map(|(_, header)| header.tenant);
        #[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
        {
            let _ = suspension_id;
            Err(crate::suspension::unsupported())
        }
    }

    /// What the Suspensions here hold of the prepared store, for a prune.
    ///
    /// Read it after the listing the same prune reads: a sandbox suspended in between is in one of
    /// them. Each Suspension is named by its own identity in place of an Instance's.
    ///
    /// # Errors
    ///
    /// Returns [`SuspensionFailure::Store`] when the store cannot be read, so nothing in the
    /// prepared store can be shown unused.
    pub fn suspension_holds(&self) -> Result<crate::InstanceHolds, SuspensionFailure> {
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        return crate::suspension::Suspensions::at(&self.state_root)
            .generation_holds()
            .map_err(|error| SuspensionFailure::Store(error.to_string()));
        #[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
        Ok(crate::InstanceHolds::default())
    }

    /// Destroys a Suspension without resuming it.
    ///
    /// # Errors
    ///
    /// Returns the typed failure when the identity is malformed, a resume holds the Suspension, or
    /// the store refuses.
    pub fn destroy_suspension(&self, suspension_id: &str) -> Result<(), SuspensionFailure> {
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        return self.destroy_here(suspension_id);
        #[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
        {
            let _ = suspension_id;
            Err(crate::suspension::unsupported())
        }
    }

    /// What this host has left for sandboxes, read now.
    #[must_use]
    pub fn capacity(&self) -> crate::capacity::HostCapacity {
        crate::capacity::read(&self.state_root)
    }
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod here;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod repeated;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub(super) use here::recover;
