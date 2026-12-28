//! The size a sandbox was created with, as its `create` line carries it.

use serde::{Deserialize, Serialize};

/// What a sandbox may use, which is what its running time is charged by.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Size {
    pub cpu_count: u16,
    pub memory_mb: u64,
    pub disk_mb: u64,
}

impl Size {
    #[must_use]
    pub fn of(shape: &soma::MachineShape) -> Self {
        Self {
            cpu_count: shape.vcpu_count(),
            memory_mb: shape.memory_mib(),
            disk_mb: shape.storage_mib(),
        }
    }
}
