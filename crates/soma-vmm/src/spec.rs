use std::{
    error::Error,
    fmt,
    num::{NonZeroU16, NonZeroU64},
};

use crate::GenerationId;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VcpuCount(NonZeroU16);

impl VcpuCount {
    /// Creates a non-zero virtual CPU count.
    ///
    /// # Errors
    ///
    /// Returns [`SpecError::Zero`] when `value` is zero.
    pub fn new(value: u16) -> Result<Self, SpecError> {
        NonZeroU16::new(value)
            .map(Self)
            .ok_or(SpecError::Zero("vCPU count"))
    }

    #[must_use]
    pub const fn get(self) -> u16 {
        self.0.get()
    }
}

macro_rules! nonzero_bytes {
    ($name:ident, $label:literal) => {
        #[derive(Clone, Copy, Debug, Eq, PartialEq)]
        pub struct $name(NonZeroU64);

        impl $name {
            /// Creates a non-zero byte quantity.
            ///
            /// # Errors
            ///
            /// Returns [`SpecError::Zero`] when `value` is zero.
            pub fn new(value: u64) -> Result<Self, SpecError> {
                NonZeroU64::new(value)
                    .map(Self)
                    .ok_or(SpecError::Zero($label))
            }

            #[must_use]
            pub const fn get(self) -> u64 {
                self.0.get()
            }
        }
    };
}

/// The version of the machine contract a Generation was built under.
///
/// The provider layer is contract-neutral and cannot name the machine contract type itself, so
/// the version travels as data and the `x86_64` provider resolves it before it restores anything.
/// A version it does not implement is refused there rather than read back out of the snapshot,
/// which would only agree with itself.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ContractVersion(NonZeroU16);

impl ContractVersion {
    /// Creates a non-zero contract version.
    ///
    /// # Errors
    ///
    /// Returns [`SpecError::Zero`] when `value` is zero.
    pub fn new(value: u16) -> Result<Self, SpecError> {
        NonZeroU16::new(value)
            .map(Self)
            .ok_or(SpecError::Zero("machine contract version"))
    }

    #[must_use]
    pub const fn get(self) -> u16 {
        self.0.get()
    }
}

nonzero_bytes!(MemoryBytes, "memory bytes");
nonzero_bytes!(DiskBytes, "writable disk bytes");
nonzero_bytes!(HotplugBytes, "hotplug region bytes");

/// The exact effective dimensions of one certified machine.
///
/// The machine contract travels with them as the portable version that names it. The provider
/// layer is contract-neutral and cannot name the machine contract type itself, so the version is
/// carried here as data and the `x86_64` provider resolves it before it restores anything. A
/// version this build does not implement is refused by that resolution rather than being read
/// back out of the snapshot, which would only agree with itself.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MachineSpec {
    vcpus: VcpuCount,
    memory: MemoryBytes,
    writable_disk: DiskBytes,
    contract: ContractVersion,
    hotplug: Option<HotplugBytes>,
}

impl MachineSpec {
    /// Names the shape of one machine, at the contract version the version 1 machine is.
    ///
    /// The default is the oldest contract this build implements, so a caller that knows only the
    /// shape cannot accidentally claim a machine contract it never asserted. A caller that does
    /// know names it with [`Self::with_contract`].
    #[must_use]
    pub const fn new(vcpus: VcpuCount, memory: MemoryBytes, writable_disk: DiskBytes) -> Self {
        Self {
            vcpus,
            memory,
            writable_disk,
            contract: ContractVersion(NonZeroU16::MIN),
            hotplug: None,
        }
    }

    /// Names the contract version this machine was built under.
    #[must_use]
    pub const fn with_contract(self, contract: ContractVersion) -> Self {
        Self { contract, ..self }
    }

    /// Declares a resizable memory region of `hotplug` bytes beside the boot memory.
    ///
    /// A machine without one is the machine every earlier Generation was; the region is part of
    /// what a Generation declares, so it cannot appear at launch without having been certified.
    #[must_use]
    pub const fn with_hotplug(self, hotplug: HotplugBytes) -> Self {
        Self {
            hotplug: Some(hotplug),
            ..self
        }
    }

    /// The size of the resizable memory region, when the machine has one.
    #[must_use]
    pub const fn hotplug(self) -> Option<HotplugBytes> {
        self.hotplug
    }

    /// The contract version this machine was built under.
    #[must_use]
    pub const fn contract(self) -> ContractVersion {
        self.contract
    }

    #[must_use]
    pub const fn vcpus(self) -> VcpuCount {
        self.vcpus
    }

    #[must_use]
    pub const fn memory(self) -> MemoryBytes {
        self.memory
    }

    #[must_use]
    pub const fn writable_disk(self) -> DiskBytes {
        self.writable_disk
    }
}

/// Maximum number of extra dynamic data-volume slots (`0..=4`, mapping to `/dev/vdd`..`/dev/vdg`).
pub const MAX_EXTRA_VOLUMES: u8 = 4;

/// The optional devices a Generation declared.
///
/// The machine a provider builds must be the machine the Generation was certified as, so the
/// declaration travels with the Generation rather than being read back out of the artifacts.
/// An artifact set can only agree with itself; the point of naming the set here is that the
/// machine the caller asked for and the machine the artifacts describe are checked against
/// each other.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DeclaredDevices {
    writable_disk: bool,
    network: bool,
    volume_capacity: Option<NonZeroU64>,
    extra_volumes: u8,
}

impl DeclaredDevices {
    #[must_use]
    pub const fn new(writable_disk: bool, network: bool) -> Self {
        Self {
            writable_disk,
            network,
            volume_capacity: None,
            extra_volumes: 0,
        }
    }

    /// Adds the declared capacity of the durable volume slot.
    #[must_use]
    pub const fn with_volume_capacity(mut self, volume_capacity: NonZeroU64) -> Self {
        self.volume_capacity = Some(volume_capacity);
        self
    }

    /// Declares `count` (`0..=4`) extra dynamic data-volume slots beside slot 6.
    ///
    /// # Panics
    ///
    /// Panics if `count > MAX_EXTRA_VOLUMES`. Use [`Self::try_with_extra_volumes`] for untrusted
    /// inputs.
    #[must_use]
    pub const fn with_extra_volumes(mut self, count: u8) -> Self {
        assert!(count <= MAX_EXTRA_VOLUMES, "extra volume count exceeds 4");
        self.extra_volumes = count;
        self
    }

    /// Fallible version of [`Self::with_extra_volumes`], returning `None` if `count > 4`.
    #[must_use]
    pub const fn try_with_extra_volumes(mut self, count: u8) -> Option<Self> {
        if count > MAX_EXTRA_VOLUMES {
            return None;
        }
        self.extra_volumes = count;
        Some(self)
    }

    /// Number of declared extra dynamic data-volume slots (`0..=4`).
    #[must_use]
    pub const fn extra_volumes(self) -> u8 {
        self.extra_volumes
    }

    /// The declared capacity of the durable volume slot.
    #[must_use]
    pub const fn volume_capacity(self) -> Option<NonZeroU64> {
        self.volume_capacity
    }

    /// Whether this Generation declared writable storage, and so has a private overlay.
    #[must_use]
    pub const fn writable_disk(self) -> bool {
        self.writable_disk
    }

    /// Whether this Generation declared a network device.
    #[must_use]
    pub const fn network(self) -> bool {
        self.network
    }
}

/// Immutable reference to one certified artifact set and its exact effective Machine dimensions.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Generation {
    id: GenerationId,
    machine: MachineSpec,
    devices: DeclaredDevices,
}

impl Generation {
    #[must_use]
    pub const fn new(id: GenerationId, machine: MachineSpec, devices: DeclaredDevices) -> Self {
        Self {
            id,
            machine,
            devices,
        }
    }

    #[must_use]
    pub const fn id(&self) -> GenerationId {
        self.id
    }

    #[must_use]
    pub const fn machine(&self) -> MachineSpec {
        self.machine
    }

    #[must_use]
    pub const fn devices(&self) -> DeclaredDevices {
        self.devices
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SpecError {
    Zero(&'static str),
}

impl fmt::Display for SpecError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Zero(field) => write!(formatter, "{field} must be non-zero"),
        }
    }
}

impl Error for SpecError {}
