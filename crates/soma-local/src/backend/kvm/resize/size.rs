//! The size a machine was last given.

use super::super::lifecycle::Live;
use crate::{DimensionState, MemoryResize};

/// The size a machine has, which a live resize may have moved from the one it was launched with.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::backend::kvm) struct Size {
    pub(in crate::backend::kvm) vcpus: u16,
    pub(in crate::backend::kvm) memory_mib: u64,
}

impl Live {
    pub(in crate::backend::kvm) const fn size(&self) -> Size {
        Size {
            vcpus: self.cpu_limit,
            memory_mib: self.given_mib,
        }
    }

    /// Keeps the total a resize answered with, which is what its caller records and bills.
    pub(super) fn take_given(&mut self, memory: &MemoryResize) {
        if matches!(
            memory.state,
            DimensionState::AppliedLive | DimensionState::Partial
        ) {
            self.given_mib = memory.total_mb;
        }
    }
}
