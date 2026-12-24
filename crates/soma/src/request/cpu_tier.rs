use serde::{Deserialize, Serialize};

/// CPU scheduling tier requested for a sandbox.
///
/// - [`Self::Shared`] (default): host-configured elastic bursting with proportional `cpu.weight`
///   (`100 * vcpus`).
/// - [`Self::Dedicated`]: strict `cpu.max` capped at the requested vCPU allocation (no bursting)
///   with proportional `cpu.weight`.
/// - [`Self::Eco`]: host-configured elastic bursting with low `cpu.weight` (`50`), yielding host
///   CPU to `shared` and `dedicated` sandboxes under contention.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CpuTier {
    #[default]
    Shared,
    Dedicated,
    Eco,
}

impl CpuTier {
    /// Parses a wire `cpu_tier` value (`"shared"`, `"dedicated"`, or `"eco"`).
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "shared" => Some(Self::Shared),
            "dedicated" => Some(Self::Dedicated),
            "eco" => Some(Self::Eco),
            _ => None,
        }
    }

    /// Canonical lowercase wire name for this tier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Shared => "shared",
            Self::Dedicated => "dedicated",
            Self::Eco => "eco",
        }
    }

    /// Whether this tier is the default `shared` tier.
    #[must_use]
    pub const fn is_shared(self) -> bool {
        matches!(self, Self::Shared)
    }

    /// Whether this tier enforces strict dedicated CPU limits (no opportunistic bursting).
    #[must_use]
    pub const fn is_dedicated(self) -> bool {
        matches!(self, Self::Dedicated)
    }

    /// Whether this tier runs at low idle-burst eco priority.
    #[must_use]
    pub const fn is_eco(self) -> bool {
        matches!(self, Self::Eco)
    }
}

#[cfg(test)]
mod tests {
    use super::CpuTier;

    #[test]
    fn cpu_tier_defaults_to_shared_and_parses_all_three_wire_values() {
        assert_eq!(CpuTier::default(), CpuTier::Shared);
        assert!(
            CpuTier::Shared.is_shared()
                && !CpuTier::Shared.is_dedicated()
                && !CpuTier::Shared.is_eco()
        );
        assert!(CpuTier::Dedicated.is_dedicated() && !CpuTier::Dedicated.is_eco());
        assert!(CpuTier::Eco.is_eco() && !CpuTier::Eco.is_dedicated());

        for (raw, expected) in [
            ("shared", CpuTier::Shared),
            ("dedicated", CpuTier::Dedicated),
            ("eco", CpuTier::Eco),
        ] {
            assert_eq!(CpuTier::parse(raw), Some(expected));
            assert_eq!(expected.as_str(), raw);
            let encoded = serde_json::to_string(&expected).expect("encodes");
            assert_eq!(encoded, format!("\"{raw}\""));
            let decoded: CpuTier = serde_json::from_str(&encoded).expect("decodes");
            assert_eq!(decoded, expected);
        }

        for invalid in ["", "ECO", "Shared", "bogus", "burst"] {
            assert_eq!(CpuTier::parse(invalid), None, "{invalid} must be rejected");
        }
    }
}
