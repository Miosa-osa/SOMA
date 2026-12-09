//! The machine bounds one compiler-policy version admits, and the versions this compiler has
//! limits for.

use super::profile::{
    GUEST_CACHE_POLICY_VERSION, LARGE_DISK_POLICY_VERSION, NET_OFFLOAD_POLICY_VERSION,
    WIDE_CPU_POLICY_VERSION, WIDE_MEMORY_POLICY_VERSION,
};

/// The machine bounds one compiler-policy version admits.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ProfileLimits {
    /// The largest vCPU count.
    pub max_vcpus: u16,
    /// The largest guest RAM in MiB.
    pub max_memory_mib: u64,
}

impl ProfileLimits {
    /// The limits of one compiler-policy version, or `None` for a version with no limits.
    #[must_use]
    pub const fn for_version(version: u16) -> Option<Self> {
        match version {
            1 => Some(Self {
                max_vcpus: soma_kvm::V1_MAX_VCPUS,
                max_memory_mib: 3 * 1024,
            }),
            // Version 3 is version 2's machine plus a device, and version 4 is version 3's
            // machine plus another one, so their bounds are version 2's.
            2..=4 => Some(Self {
                max_vcpus: soma_kvm::V2_MAX_VCPUS,
                max_memory_mib: 16 * 1024,
            }),
            WIDE_CPU_POLICY_VERSION => Some(Self {
                max_vcpus: soma_kvm::V4_MAX_VCPUS,
                max_memory_mib: 16 * 1024,
            }),
            WIDE_MEMORY_POLICY_VERSION
            | LARGE_DISK_POLICY_VERSION
            | GUEST_CACHE_POLICY_VERSION
            | NET_OFFLOAD_POLICY_VERSION => Some(Self {
                max_vcpus: soma_kvm::V4_MAX_VCPUS,
                max_memory_mib: soma_kvm::V5_MAX_MEMORY_BYTES / (1024 * 1024),
            }),
            _ => None,
        }
    }
}
