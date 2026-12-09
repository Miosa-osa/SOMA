//! The versioned `x86_64` machine contract as portable data.
//!
//! A Generation is built under exactly one machine contract and a snapshot is restored against
//! exactly one. Version 1 is the certified single-vCPU machine with a three-gigabyte ceiling.
//! Version 2 admits up to eight vCPUs and sixteen gigabytes, drops `noapic` so the guest
//! programs the I/O APIC, and publishes an Intel MP table because it boots with ACPI off and
//! the MP table is then the only way the kernel finds its application processors.
//!
//! Only the data a host that cannot boot the machine must still be able to compose and verify
//! lives here; the boot machine itself is under the `x86_64` module. This mirrors
//! [`crate::cmdline`], which is portable for the same reason.

use std::fmt;

use crate::mptable;

mod uefi;

pub use uefi::{
    Firmware, UEFI_V1_MAX_MEMORY_BYTES, UEFI_V1_MAX_VCPUS, UEFI_V1_MIN_MEMORY_BYTES,
    UEFI_V1_VERSION, UefiContract,
};

/// Smallest guest RAM a machine contract admits.
pub const MIN_MEMORY_BYTES: u64 = 128 * 1024 * 1024;
/// Guest RAM granularity every contract fixes.
pub const MEMORY_STEP_BYTES: u64 = 4096;
/// Version number of the single-vCPU contract.
pub const V1_VERSION: u16 = 1;
/// Version number of the multi-vCPU contract.
pub const V2_VERSION: u16 = 2;
/// Version number of the multi-vCPU contract that adds the virtio-mem device.
pub const V3_VERSION: u16 = 3;
/// Version number of the 16-vCPU machine contract.
pub const V4_VERSION: u16 = 4;
/// Version number of the 32 GiB fixed-memory machine contract.
pub const V5_VERSION: u16 = 5;
/// Version number of the machine with a guest cache geometry.
pub const V6_VERSION: u16 = 6;
/// Version number of the machine with high-throughput virtio-net offloads and 1024-entry rings.
pub const V7_VERSION: u16 = 7;
/// The one vCPU version 1 admits.
pub const V1_MAX_VCPUS: u16 = 1;
/// The eight vCPUs version 2 admits.
pub const V2_MAX_VCPUS: u16 = 8;
/// The sixteen vCPUs version 4 admits.
pub const V4_MAX_VCPUS: u16 = mptable::MAX_PROCESSORS;
/// The three-gigabyte guest RAM ceiling version 1 admits.
pub const V1_MAX_MEMORY_BYTES: u64 = 3 * 1024 * 1024 * 1024;
/// The sixteen-gigabyte guest RAM ceiling version 2 admits.
pub const V2_MAX_MEMORY_BYTES: u64 = 16 * 1024 * 1024 * 1024;
/// The 32 GiB fixed-memory ceiling version 5 admits.
pub const V5_MAX_MEMORY_BYTES: u64 = 32 * 1024 * 1024 * 1024;

/// The fixed ordered diagnostic arguments of machine contract version 1.
pub const V1_BASE_ARGUMENTS: [&str; 10] = [
    "console=ttyS0",
    "reboot=k",
    "panic=1",
    "nomodule",
    "random.trust_cpu=off",
    "pci=off",
    "acpi=off",
    "noapic",
    "cryptomgr.notests",
    "clocksource=kvm-clock",
];

/// The fixed ordered arguments of machine contract version 2.
///
/// Identical to version 1 except that `noapic` is gone: the whole point of version 2 is that
/// the guest brings up its application processors and routes device interrupts through the
/// I/O APIC the MP table describes, and `noapic` would forbid exactly that.
pub const V2_BASE_ARGUMENTS: [&str; 9] = [
    "console=ttyS0",
    "reboot=k",
    "panic=1",
    "nomodule",
    "random.trust_cpu=off",
    "pci=off",
    "acpi=off",
    "cryptomgr.notests",
    "clocksource=kvm-clock",
];

/// One of the machine contracts this implementation understands.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MachineContract {
    /// The certified single-vCPU machine.
    V1,
    /// The multi-vCPU machine that discovers processors through an MP table.
    V2,
    /// Version 2 plus a virtio-mem device (the device set's memory slot), so memory can be
    /// plugged and unplugged live.
    V3,
    /// The fixed-memory MP table machine with up to sixteen processors.
    V4,
    /// The fixed-memory machine with up to sixteen processors and 32 GiB of RAM.
    V5,
    /// Version 5 with fixed, usable cache geometry in guest CPUID.
    V6,
    /// Version 6 with virtio-net checksum, TSO4/TSO6, mergeable RX buffers, and 1024-entry rings.
    V7,
}

/// A contract version this implementation does not implement.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct UnknownContractVersion {
    /// The version read from the Generation.
    pub version: u16,
}

impl fmt::Display for UnknownContractVersion {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "unknown machine contract version {}",
            self.version
        )
    }
}

impl std::error::Error for UnknownContractVersion {}

impl MachineContract {
    /// Every contract this implementation understands, oldest first.
    pub const ALL: [Self; 7] = [
        Self::V1,
        Self::V2,
        Self::V3,
        Self::V4,
        Self::V5,
        Self::V6,
        Self::V7,
    ];

    /// The contract's version number.
    #[must_use]
    pub const fn version(self) -> u16 {
        match self {
            Self::V1 => V1_VERSION,
            Self::V2 => V2_VERSION,
            Self::V3 => V3_VERSION,
            Self::V4 => V4_VERSION,
            Self::V5 => V5_VERSION,
            Self::V6 => V6_VERSION,
            Self::V7 => V7_VERSION,
        }
    }

    /// The contract a version number names, or `None` when it is unknown.
    #[must_use]
    pub const fn from_version(version: u16) -> Option<Self> {
        match version {
            V1_VERSION => Some(Self::V1),
            V2_VERSION => Some(Self::V2),
            V3_VERSION => Some(Self::V3),
            V4_VERSION => Some(Self::V4),
            V5_VERSION => Some(Self::V5),
            V6_VERSION => Some(Self::V6),
            V7_VERSION => Some(Self::V7),
            _ => None,
        }
    }

    /// The contract a version number names, refusing an unknown one.
    ///
    /// # Errors
    ///
    /// Returns [`UnknownContractVersion`] for a version this implementation does not build.
    pub const fn require(version: u16) -> Result<Self, UnknownContractVersion> {
        match Self::from_version(version) {
            Some(contract) => Ok(contract),
            None => Err(UnknownContractVersion { version }),
        }
    }

    /// The largest vCPU count this contract admits.
    #[must_use]
    pub const fn max_vcpus(self) -> u16 {
        match self {
            Self::V1 => V1_MAX_VCPUS,
            Self::V2 | Self::V3 => V2_MAX_VCPUS,
            Self::V4 | Self::V5 | Self::V6 | Self::V7 => V4_MAX_VCPUS,
        }
    }

    /// The smallest guest RAM this contract admits.
    #[must_use]
    pub const fn min_memory_bytes(self) -> u64 {
        MIN_MEMORY_BYTES
    }

    /// The largest guest RAM this contract admits.
    #[must_use]
    pub const fn max_memory_bytes(self) -> u64 {
        match self {
            Self::V1 => V1_MAX_MEMORY_BYTES,
            Self::V2 | Self::V3 | Self::V4 => V2_MAX_MEMORY_BYTES,
            Self::V5 | Self::V6 | Self::V7 => V5_MAX_MEMORY_BYTES,
        }
    }

    /// The guest RAM granularity this contract fixes.
    #[must_use]
    pub const fn memory_step_bytes(self) -> u64 {
        MEMORY_STEP_BYTES
    }

    /// The fixed ordered diagnostic arguments this contract boots with.
    #[must_use]
    pub const fn base_arguments(self) -> &'static [&'static str] {
        match self {
            Self::V1 => &V1_BASE_ARGUMENTS,
            Self::V2 | Self::V3 | Self::V4 | Self::V5 | Self::V6 | Self::V7 => &V2_BASE_ARGUMENTS,
        }
    }

    /// Whether the machine writes an Intel MP table into guest memory before the guest runs.
    #[must_use]
    pub const fn writes_mp_table(self) -> bool {
        !matches!(self, Self::V1)
    }

    /// Whether the machine has a virtio-mem device that can plug and unplug guest memory.
    #[must_use]
    pub const fn has_memory_device(self) -> bool {
        matches!(self, Self::V3)
    }

    /// Whether the machine enables high-throughput virtio-net offloads and 1024-entry rings.
    #[must_use]
    pub const fn has_net_offloads(self) -> bool {
        matches!(self, Self::V7)
    }

    /// Whether a vCPU count is one this contract admits.
    #[must_use]
    pub const fn accepts_vcpus(self, vcpus: u16) -> bool {
        vcpus >= 1 && vcpus <= self.max_vcpus()
    }

    /// Whether a guest RAM size is one this contract admits.
    #[must_use]
    pub const fn accepts_memory(self, bytes: u64) -> bool {
        bytes >= MIN_MEMORY_BYTES
            && bytes <= self.max_memory_bytes()
            && bytes.is_multiple_of(MEMORY_STEP_BYTES)
    }
}

#[cfg(test)]
mod tests;
