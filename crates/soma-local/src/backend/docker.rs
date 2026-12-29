mod cleanup;
mod command;
mod container;
mod execute;
mod inspect;
mod launch;
mod network;
mod probe;
mod process;
mod resize;
mod resolve;
mod start;
mod stop;

use std::collections::BTreeMap;

use soma::{BackendFailure, BackendFailureKind, BackendKind, InstanceId};

use super::{LocalFailure, clock::OperationClocks};

pub(crate) use network::network_mode;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub(super) use probe::is_available;
pub(super) use probe::probe;
pub(crate) use resize::resize_container;

pub(crate) struct DockerBackend {
    clocks: OperationClocks,
    /// Each Instance whose last launch did not get as far as a started container, with the mark of
    /// the container it asked for, if it asked for one. What is there under the name can be
    /// another launch's, and only a container with the mark is released.
    unstarted: BTreeMap<InstanceId, Option<String>>,
}

impl DockerBackend {
    pub(super) fn open() -> Result<Self, LocalFailure> {
        probe()?;
        Ok(Self {
            clocks: OperationClocks::new(),
            unstarted: BTreeMap::new(),
        })
    }

    pub(super) const fn kind() -> BackendKind {
        BackendKind::DockerContainer
    }

    /// Refuses an operation this backend has no machine to perform against.
    pub(super) fn unsupported(&mut self, operation: &soma::OperationId) -> BackendFailure {
        self.failure(operation, BackendFailureKind::Unsupported)
    }

    /// A failure dated by the operation's own clock.
    ///
    /// The engine refuses a failure dated before the milestone it follows, and then reports
    /// mismatched evidence in place of the reason.
    fn failure(
        &mut self,
        operation: &soma::OperationId,
        kind: BackendFailureKind,
    ) -> BackendFailure {
        BackendFailure::new(kind, self.clocks.elapsed_ns(operation))
    }
}
