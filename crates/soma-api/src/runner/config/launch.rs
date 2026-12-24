//! What a create launches: the image, the shapes `size` may select, and the idle timeout.
//!
//! A create names a size, not a machine. An absent `size`, or `xs`, selects [`LaunchConfig::shape`],
//! which is the shape the host was sized and prewarmed for. `large` selects [`LaunchConfig::large`],
//! which a runner only has when an operator configured one. Keeping both shapes here rather than on
//! the create path is what makes "this host serves large machines" a property of the host rather
//! than a request a caller can invent.

use std::{collections::BTreeMap, io};

use serde::Deserialize;
use soma::{Capabilities, MachineShape, NetworkPolicy};

/// The default hard lifetime timeout a create gets when neither the request nor the tenant names one.
const DEFAULT_TIMEOUT_SECONDS: u64 = crate::runner::idle::DEFAULT_IDLE_TIMEOUT_SECONDS;

/// The vCPUs a large machine gets when an operator names none: the machine contract v2 ceiling.
const DEFAULT_LARGE_VCPU_COUNT: u16 = 8;
/// The guest RAM a large machine gets when an operator names none: the contract v2 ceiling.
const DEFAULT_LARGE_MEMORY_MIB: u64 = 16 * 1024;
/// The writable storage a large machine gets when an operator names none.
const DEFAULT_LARGE_STORAGE_MIB: u64 = 20 * 1024;

/// What a create launches, and what the compact create answer reports about it.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "operator config carries independent optional launch booleans"
)]
pub struct LaunchConfig {
    pub image: String,
    /// Optional map from requested OCI references (e.g. `"ubuntu:24.04"`, `"ubuntu:noble"`,
    /// `"docker.io/library/ubuntu:24.04"`) to prewarmed Generation image references served locally.
    #[serde(default)]
    pub image_generations: BTreeMap<String, String>,
    /// The shape a create gets when it names no size, or names `xs`.
    pub shape: MachineShape,
    /// Optional shape for `size: "small"` when this runner serves it.
    #[serde(default)]
    pub small: Option<SizedShape>,
    /// Optional shape for `size: "medium"` when this runner serves it.
    #[serde(default)]
    pub medium: Option<SizedShape>,
    /// Optional shape for `size: "large"` when this runner serves it.
    #[serde(default)]
    pub large: Option<LargeShape>,
    /// The template id the compact answer reports, as the standard path's `template_id`.
    pub template_id: String,
    #[serde(default = "default_timeout_seconds")]
    pub default_timeout_seconds: u64,
    /// Whether the default shape reaches the public internet. On unless an operator says off.
    #[serde(default = "default_public_egress")]
    pub public_egress: bool,
    /// Whether a create may ask for `network.egress: "unrestricted"`. Off unless an operator says on.
    #[serde(default)]
    pub allow_unrestricted_egress: bool,
    /// Writeback mode for ephemeral private overlays (skips host `fdatasync` on guest flush).
    /// Defaults to `true` for ephemeral runner sandboxes; never applies to durable volumes.
    #[serde(default = "default_ephemeral_writeback")]
    pub ephemeral_writeback: bool,
    /// Opt-in transparent hugepages (`MADV_HUGEPAGE`) for dedicated compute runner VMs.
    #[serde(default)]
    pub huge_pages: bool,
    /// Optional CPU tier (`"shared"` or `"dedicated"`); `"dedicated"` disables CPU bursting.
    #[serde(default)]
    pub cpu_tier: Option<String>,
}

impl LaunchConfig {
    /// Whether this runner launches sandboxes in dedicated (non-bursting) CPU tier.
    #[must_use]
    pub fn dedicated_cpu(&self) -> bool {
        self.cpu_tier.as_deref() == Some("dedicated")
    }

    /// Resolves a requested `image` parameter against `image_generations` or the runner's default
    /// image, normalizing bare Docker Hub library names (`ubuntu:24.04` <->
    /// `docker.io/library/ubuntu:24.04`). Returns `None` for custom images so the caller falls
    /// back with `400 RUNNER_UNSUPPORTED_REQUEST`.
    #[must_use]
    pub fn resolve_image(&self, requested: &str) -> Option<&str> {
        let trimmed = requested.trim();
        if trimmed.is_empty() {
            return None;
        }
        if let Some(mapped) = self.image_generations.get(trimmed) {
            return Some(mapped.as_str());
        }
        let canonical = canonical_oci_ref(trimmed);
        if let Some(mapped) = self.image_generations.get(canonical) {
            return Some(mapped.as_str());
        }
        for (key, value) in &self.image_generations {
            if canonical_oci_ref(key) == canonical {
                return Some(value.as_str());
            }
        }
        if trimmed == self.image || canonical == canonical_oci_ref(&self.image) {
            return Some(self.image.as_str());
        }
        None
    }

    /// What a fork or a restore that states `stated` launches: the image a create under that
    /// name does, or the reference itself when no create name reads as it. The engine holds either
    /// to the workload the source was launched with.
    #[must_use]
    pub fn relaunch_image<'a>(&'a self, stated: &'a str) -> &'a str {
        self.resolve_image(stated).unwrap_or(stated)
    }

    /// Validates launch image, optional sized shapes, and `image_generations` entries at startup.
    pub(crate) fn validate(&self) -> io::Result<()> {
        let invalid = |msg: &str| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("runner configuration: {msg}"),
            )
        };
        if self.default_timeout_seconds > crate::runner::idle::MAX_IDLE_TIMEOUT_SECONDS {
            return Err(invalid("default_timeout_seconds must be 0 to 86400"));
        }
        soma::OciImage::parse(self.image.clone())
            .map_err(|_| invalid("launch.image is not a valid OCI reference"))?;
        for (requested, target) in &self.image_generations {
            if requested.trim().is_empty() {
                return Err(invalid("launch.image_generations keys must not be empty"));
            }
            soma::OciImage::parse(target.clone()).map_err(|_| {
                invalid("launch.image_generations value is not a valid OCI reference")
            })?;
        }
        if let Some(small) = &self.small {
            MachineShape::new(small.vcpu_count, small.memory_mib, small.storage_mib)
                .map_err(|_| invalid("launch.small is not a valid machine shape"))?;
        }
        if let Some(medium) = &self.medium {
            MachineShape::new(medium.vcpu_count, medium.memory_mib, medium.storage_mib)
                .map_err(|_| invalid("launch.medium is not a valid machine shape"))?;
        }
        if let Some(large) = &self.large {
            MachineShape::new(large.vcpu_count, large.memory_mib, large.storage_mib)
                .map_err(|_| invalid("launch.large is not a valid machine shape"))?;
        }
        Ok(())
    }

    /// Gives the default shape its network, once, after the configuration is parsed.
    pub(crate) fn apply_egress_default(&mut self) {
        if self.public_egress
            && self.shape.capabilities().network_policy()
                == Capabilities::isolated().network_policy()
        {
            self.shape = self
                .shape
                .clone()
                .with_capabilities(Capabilities::isolated().with_network_access());
        }
    }

    /// The first key whose machines would need a network this host cannot give.
    pub fn unservable_network(
        &self,
        serves: impl Fn(&NetworkPolicy) -> bool,
    ) -> Option<&'static str> {
        let policy = self.shape.capabilities().network_policy();
        if !serves(policy) {
            let defaulted = Capabilities::isolated().with_network_access();
            return Some(
                if self.public_egress && policy == defaulted.network_policy() {
                    "launch.public_egress"
                } else {
                    "launch.shape"
                },
            );
        }
        if let Some(small) = &self.small
            && !serves(small.machine_shape().capabilities().network_policy())
        {
            return Some("launch.small.public_egress");
        }
        if let Some(medium) = &self.medium
            && !serves(medium.machine_shape().capabilities().network_policy())
        {
            return Some("launch.medium.public_egress");
        }
        if let Some(large) = &self.large
            && !serves(large.machine_shape().capabilities().network_policy())
        {
            return Some("launch.large.public_egress");
        }
        let unrestricted = Capabilities::isolated().with_unrestricted_network();
        if self.allow_unrestricted_egress && !serves(unrestricted.network_policy()) {
            return Some("launch.allow_unrestricted_egress");
        }
        None
    }
}

/// An explicit machine shape configured for `size: "small"` or `size: "medium"`.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SizedShape {
    pub vcpu_count: u16,
    pub memory_mib: u64,
    pub storage_mib: u64,
    /// Whether this size reaches the public internet. On unless an operator says off.
    #[serde(default = "default_public_egress")]
    pub public_egress: bool,
}

impl SizedShape {
    /// The machine shape this block describes.
    ///
    /// # Panics
    ///
    /// Panics only if a configured shape is invalid, which startup validation refuses.
    #[must_use]
    pub fn machine_shape(&self) -> MachineShape {
        let capabilities = if self.public_egress {
            Capabilities::isolated().with_network_access()
        } else {
            Capabilities::isolated()
        };
        MachineShape::new(self.vcpu_count, self.memory_mib, self.storage_mib)
            .expect("a validated sized shape is a valid machine shape")
            .with_capabilities(capabilities)
    }
}

/// The large machine a `size: "large"` create selects.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LargeShape {
    #[serde(default = "default_large_vcpu_count")]
    pub vcpu_count: u16,
    #[serde(default = "default_large_memory_mib")]
    pub memory_mib: u64,
    #[serde(default = "default_large_storage_mib")]
    pub storage_mib: u64,
    /// Whether a large machine reaches the public internet. On unless an operator says off.
    #[serde(default = "default_public_egress")]
    pub public_egress: bool,
}

impl LargeShape {
    /// The machine shape this block describes.
    ///
    /// # Panics
    ///
    /// Panics only if a configured shape is invalid, which startup validation refuses.
    #[must_use]
    pub fn machine_shape(&self) -> MachineShape {
        let capabilities = if self.public_egress {
            Capabilities::isolated().with_network_access()
        } else {
            Capabilities::isolated()
        };
        MachineShape::new(self.vcpu_count, self.memory_mib, self.storage_mib)
            .expect("a validated large shape is a valid machine shape")
            .with_capabilities(capabilities)
    }
}

fn canonical_oci_ref(reference: &str) -> &str {
    let trimmed = reference.trim();
    trimmed
        .strip_prefix("docker.io/library/")
        .or_else(|| trimmed.strip_prefix("library/"))
        .unwrap_or(trimmed)
}

const fn default_timeout_seconds() -> u64 {
    DEFAULT_TIMEOUT_SECONDS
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

const fn default_public_egress() -> bool {
    true
}

const fn default_ephemeral_writeback() -> bool {
    true
}

#[cfg(test)]
mod tests;
