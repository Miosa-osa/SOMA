//! The backend half of a suspension (ADR 0034): the guest retires its session and parks, and the
//! machine is read into the staging directory a Suspension store seals from.

use std::path::Path;

use crate::{BackendFailureKind, InstanceId, OperationId};

/// One exact Instance to suspend, and where its plaintext members are staged.
#[derive(Clone, Copy)]
pub struct SuspendRequest<'a> {
    operation_id: &'a OperationId,
    instance_id: &'a InstanceId,
    staging: &'a Path,
    begin: &'a dyn Fn() -> bool,
}

impl<'a> SuspendRequest<'a> {
    pub(crate) const fn new(
        operation_id: &'a OperationId,
        instance_id: &'a InstanceId,
        staging: &'a Path,
        begin: &'a dyn Fn() -> bool,
    ) -> Self {
        Self {
            operation_id,
            instance_id,
            staging,
            begin,
        }
    }

    /// Records that the Instance is being suspended. A backend calls it once nothing is left to
    /// wait for and before it asks the machine for anything, so that a process that dies while a
    /// suspension only waits leaves the record of a machine that runs.
    ///
    /// # Errors
    ///
    /// Returns [`BackendFailureKind::MachineBusy`], which the backend answers with nothing asked,
    /// when that could not be recorded: the store failed, or a destroy took the Instance.
    pub fn begin(&self) -> Result<(), BackendFailureKind> {
        if (self.begin)() {
            Ok(())
        } else {
            Err(BackendFailureKind::MachineBusy)
        }
    }

    #[must_use]
    pub const fn operation_id(&self) -> &OperationId {
        self.operation_id
    }

    #[must_use]
    pub const fn instance_id(&self) -> &InstanceId {
        self.instance_id
    }

    /// The directory the machine's memory, overlay and state are read into.
    #[must_use]
    pub const fn staging(&self) -> &Path {
        self.staging
    }
}

/// What a suspension came to.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SuspendObservation {
    /// The machine was read into the staging directory and no longer runs.
    Suspended,
    /// Refused with nothing sent: the Instance cannot be suspended (its guest agent is too old,
    /// or its machine is paused, was not restored from a snapshot, serves a volume, or holds or
    /// was offered memory beyond its boot size). The machine is as it was before.
    Refused,
}
