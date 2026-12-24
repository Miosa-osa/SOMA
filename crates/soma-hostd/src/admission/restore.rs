//! Counting an Instance that already runs, whether or not the profile still has room for it.
//!
//! The gates decide what may start. An Instance a restart keeps has started, so refusing it would
//! only leave what it uses out of the count and let new Instances take it a second time.

use super::reserve::Reservation;
use crate::{
    Admission, CapacityRejection, CpuInventory, HostProfile, MemoryInventory, NetworkInventory,
    NodeId, OperatorLimits, ProcessInventory, StorageInventory, ValidShape,
};

impl Admission {
    /// Commits every dimension of `shape` past any limit, for an Instance that already runs.
    ///
    /// A dimension this leaves over its limit admits nothing new until enough is released.
    ///
    /// # Errors
    ///
    /// Returns a rejection only when the count itself would overflow.
    pub(crate) fn restore(&self, shape: &ValidShape) -> Result<Reservation, CapacityRejection> {
        self.commit(shape, &unlimited(self.profile()), |placed, free| {
            // It may fit no node and runs on one all the same, so the emptiest is charged.
            Ok(placed.unwrap_or_else(|_| {
                free.iter()
                    .max_by_key(|node| node.memory_bytes)
                    .map_or(NodeId(0), |node| node.node)
            }))
        })
    }
}

/// `profile` with every limit out of reach and the same overhead and overcommit policy.
const fn unlimited(profile: &HostProfile) -> HostProfile {
    HostProfile {
        cpu: CpuInventory {
            hardware_threads: u32::MAX,
            reserved_threads: 0,
            numa_nodes: profile.cpu.numa_nodes,
        },
        memory: MemoryInventory {
            total_bytes: u64::MAX,
            reserved_bytes: 0,
            overhead: profile.memory.overhead,
            elastic_budget_bytes: u64::MAX,
        },
        storage: StorageInventory {
            private_budget_bytes: u64::MAX,
        },
        network: NetworkInventory { units: u32::MAX },
        process: ProcessInventory {
            processes: u32::MAX,
            descriptors: u32::MAX,
        },
        limits: OperatorLimits {
            resident_instances: u32::MAX,
            concurrent_launches: u32::MAX,
            runnable_vcpus: u32::MAX,
            dirty_memory_bytes: u64::MAX,
            cleanup_slots: u32::MAX,
        },
        overcommit: profile.overcommit,
    }
}
