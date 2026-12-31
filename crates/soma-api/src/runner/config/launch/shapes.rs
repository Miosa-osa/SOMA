use serde::Deserialize;
use soma::{Capabilities, MachineShape};

/// The vCPUs a large machine gets when an operator names none: the machine contract v2 ceiling.
pub(super) const DEFAULT_LARGE_VCPU_COUNT: u16 = 8;
/// The guest RAM a large machine gets when an operator names none: the contract v2 ceiling.
pub(super) const DEFAULT_LARGE_MEMORY_MIB: u64 = 16 * 1024;
/// The writable storage a large machine gets when an operator names none.
pub(super) const DEFAULT_LARGE_STORAGE_MIB: u64 = 20 * 1024;

/// An explicit machine shape configured for `size: "small"` or `size: "medium"`.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SizedShape {
    /// Optional Generation image reference overriding `launch.image` for this size.
    #[serde(default)]
    pub image: Option<String>,
    pub vcpu_count: u16,
    pub memory_mib: u64,
    pub storage_mib: u64,
    /// Whether this size reaches the public internet. On unless an operator says off.
    #[serde(default = "super::default_public_egress")]
    pub public_egress: bool,
}

impl SizedShape {
    /// Optional per-size Generation image override.
    #[must_use]
    pub fn image(&self) -> Option<&str> {
        self.image.as_deref()
    }

    /// The machine shape this block describes.
    ///
    /// # Panics
    ///
    /// Panics only if a configured shape is invalid, which startup validation refuses.
    #[must_use]
    pub fn machine_shape(&self) -> MachineShape {
        build_shape(
            self.vcpu_count,
            self.memory_mib,
            self.storage_mib,
            self.public_egress,
        )
    }
}

/// The large machine a `size: "large"` create selects.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LargeShape {
    /// Optional Generation image reference overriding `launch.image` for `size: "large"`
    /// (for example `"soma-default:G40-v12"`).
    #[serde(default)]
    pub image: Option<String>,
    #[serde(default = "default_large_vcpu_count")]
    pub vcpu_count: u16,
    #[serde(default = "default_large_memory_mib")]
    pub memory_mib: u64,
    #[serde(default = "default_large_storage_mib")]
    pub storage_mib: u64,
    /// Whether a large machine reaches the public internet. On unless an operator says off.
    #[serde(default = "super::default_public_egress")]
    pub public_egress: bool,
}

impl LargeShape {
    /// Optional per-size Generation image override.
    #[must_use]
    pub fn image(&self) -> Option<&str> {
        self.image.as_deref()
    }

    /// The machine shape this block describes.
    ///
    /// # Panics
    ///
    /// Panics only if a configured shape is invalid, which startup validation refuses.
    #[must_use]
    pub fn machine_shape(&self) -> MachineShape {
        build_shape(
            self.vcpu_count,
            self.memory_mib,
            self.storage_mib,
            self.public_egress,
        )
    }
}

fn build_shape(vcpus: u16, memory_mib: u64, storage_mib: u64, public_egress: bool) -> MachineShape {
    let caps = if public_egress {
        Capabilities::isolated().with_network_access()
    } else {
        Capabilities::isolated()
    };
    MachineShape::new(vcpus, memory_mib, storage_mib)
        .expect("a validated configured shape is a valid machine shape")
        .with_capabilities(caps)
}

const fn default_large_vcpu_count() -> u16 {
    DEFAULT_LARGE_VCPU_COUNT
}

const fn default_large_memory_mib() -> u64 {
    DEFAULT_LARGE_MEMORY_MIB
}

const fn default_large_storage_mib() -> u64 {
    DEFAULT_LARGE_STORAGE_MIB
}
