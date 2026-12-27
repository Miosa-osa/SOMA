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
    /// `Unchanged` counts: the guest may have finished an earlier partial resize since.
    pub(super) fn take_given(&mut self, memory: &MemoryResize) {
        if matches!(
            memory.state,
            DimensionState::AppliedLive | DimensionState::Partial | DimensionState::Unchanged
        ) {
            self.given_mib = memory.total_mb;
        }
    }
}

#[cfg(test)]
mod tests {
    use soma_jail::ControlSocket;

    use super::*;
    use crate::backend::kvm::{held::Held, jailed::Jailed};

    fn answered(state: DimensionState, total_mb: u64) -> MemoryResize {
        MemoryResize {
            state,
            requested_mb: Some(4096),
            plugged_mb: total_mb - 512,
            total_mb,
            booted_mb: 512,
            ceiling_mb: 8192,
            reason: None,
        }
    }

    /// The guest finishes a partial resize after its answer, and the next answer calls that size
    /// unchanged. The caller records it all the same.
    #[test]
    fn the_size_is_the_total_last_answered_and_not_that_of_a_resize_that_did_nothing() {
        let instance = soma::InstanceId::new("c8".repeat(16)).expect("instance");
        let (supervisor, _far) = ControlSocket::pair().expect("pair");
        let held = Held::Jailed(Box::new(Jailed::for_test(supervisor)));
        let mut live = Live::for_test(&instance, held);
        for (state, total, kept) in [
            (DimensionState::Partial, 6144, 6144),
            (DimensionState::Unchanged, 4096, 4096),
            (DimensionState::Failed, 2048, 4096),
            (DimensionState::AppliedLive, 1024, 1024),
        ] {
            live.take_given(&answered(state, total));
            assert_eq!(live.size().memory_mib, kept, "{state:?}");
        }
    }
}
