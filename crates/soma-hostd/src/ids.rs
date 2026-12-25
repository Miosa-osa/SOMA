//! Fixed-width identities that cross the allocator seam.
//!
//! The allocator owns its own identities so that the ledger, the protocol, and the pool key
//! have one exact encoding.
//! Every identity rejects the all-zero value and exposes its bytes for ledger comparison.

use std::fmt;

use sha2::{Digest, Sha256};

/// Why an identity or generation was rejected.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum IdError {
    /// The value was all zero.
    Zero(&'static str),
    /// A lease generation would exceed the packed range.
    GenerationExhausted,
    /// A hexadecimal text was the wrong length or held a non-hexadecimal character.
    Hex(&'static str),
}

impl fmt::Display for IdError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Zero(label) => write!(formatter, "{label} identity is all zero"),
            Self::GenerationExhausted => formatter.write_str("lease generation exhausted"),
            Self::Hex(label) => write!(formatter, "{label} identity is not hexadecimal"),
        }
    }
}

impl std::error::Error for IdError {}

macro_rules! fixed_id {
    ($name:ident, $label:literal, $len:literal) => {
        #[doc = concat!("A validated ", stringify!($len), "-byte ", $label, " identity.")]
        #[derive(Clone, Copy, Eq, Hash, PartialEq, PartialOrd, Ord)]
        pub struct $name([u8; $len]);

        impl $name {
            /// Validates one identity.
            ///
            /// # Errors
            ///
            /// Returns [`IdError::Zero`] for the all-zero value.
            pub fn new(bytes: [u8; $len]) -> Result<Self, IdError> {
                if bytes.iter().all(|byte| *byte == 0) {
                    Err(IdError::Zero($label))
                } else {
                    Ok(Self(bytes))
                }
            }

            /// Returns the exact bytes.
            #[must_use]
            pub const fn as_bytes(&self) -> &[u8; $len] {
                &self.0
            }

            /// Parses the identity from its lowercase or uppercase hexadecimal form.
            ///
            /// # Errors
            ///
            /// Returns [`IdError::Hex`] for a text of the wrong length or with a character that
            /// is not hexadecimal, and [`IdError::Zero`] for the all-zero value.
            pub fn from_hex(text: &str) -> Result<Self, IdError> {
                // Only then can two bytes be cut out as text, and `+f` is not taken for a byte.
                if text.len() != $len * 2 || !text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                    return Err(IdError::Hex($label));
                }
                let mut bytes = [0_u8; $len];
                for (index, slot) in bytes.iter_mut().enumerate() {
                    *slot = u8::from_str_radix(&text[index * 2..index * 2 + 2], 16)
                        .map_err(|_| IdError::Hex($label))?;
                }
                Self::new(bytes)
            }

            /// Returns the identity as lowercase hexadecimal.
            #[must_use]
            pub fn hex(&self) -> String {
                self.0.iter().map(|byte| format!("{byte:02x}")).collect()
            }

            /// Returns the first four bytes as eight hex characters.
            #[must_use]
            pub fn short_hex(&self) -> String {
                self.0[..4]
                    .iter()
                    .map(|byte| format!("{byte:02x}"))
                    .collect()
            }
        }

        impl fmt::Debug for $name {
            fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(formatter, "{}({}..)", $label, self.short_hex())
            }
        }
    };
}

fixed_id!(WorkerId, "worker", 16);
fixed_id!(InstanceId, "instance", 16);
fixed_id!(OperationId, "operation", 16);
fixed_id!(VolumeId, "volume", 16);
fixed_id!(GenerationId, "generation", 32);
fixed_id!(HostProfileDigest, "host-profile", 32);
fixed_id!(SuspensionId, "suspension", 16);
fixed_id!(RequestFingerprint, "fingerprint", 32);
fixed_id!(LaunchMaterialHandle, "launch-material", 32);

impl VolumeId {
    /// The volume a fork's child receives when its checkpoint includes a durable volume.
    ///
    /// It follows from the child alone, so a caller that lost the answer to a fork can still name
    /// the disk that fork made.
    ///
    /// # Errors
    ///
    /// Returns [`IdError::Zero`] for the all-zero value, which SHA-256 has no known input for.
    pub fn of_fork(child: InstanceId) -> Result<Self, IdError> {
        let mut hash = Sha256::new();
        hash.update(b"soma.workspace.checkpoint.clone.v1");
        hash.update(child.as_bytes());
        let mut id = [0; 16];
        id.copy_from_slice(&hash.finalize()[..16]);
        Self::new(id)
    }
}

impl RequestFingerprint {
    /// Digests the exact bytes of one request into a fingerprint.
    ///
    /// SHA-256 has no known all-zero output, so the digest is accepted directly.
    #[must_use]
    pub fn of(request: &[u8]) -> Self {
        Self(Sha256::digest(request).into())
    }
}

/// The monotonically increasing lease generation of one worker.
///
/// A claim bumps the generation, so a stale handle from an earlier lease can never act on a
/// later one; the value is nonzero and fits the 56-bit packed state word.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, PartialOrd, Ord)]
pub struct LeaseGeneration(u64);

impl LeaseGeneration {
    /// The generation of a freshly constructed worker.
    pub const FIRST: Self = Self(1);
    /// The largest packable generation.
    pub const MAX: Self = Self((1 << 56) - 1);

    /// Validates one generation.
    ///
    /// # Errors
    ///
    /// Returns [`IdError::Zero`] for zero and [`IdError::GenerationExhausted`] above the
    /// packed range.
    pub fn new(value: u64) -> Result<Self, IdError> {
        if value == 0 {
            Err(IdError::Zero("lease-generation"))
        } else if value > Self::MAX.0 {
            Err(IdError::GenerationExhausted)
        } else {
            Ok(Self(value))
        }
    }

    /// Returns the raw value.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }

    /// Returns the next generation.
    ///
    /// # Errors
    ///
    /// Returns [`IdError::GenerationExhausted`] at the packed limit.
    pub fn next(self) -> Result<Self, IdError> {
        Self::new(self.0.checked_add(1).ok_or(IdError::GenerationExhausted)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identities_reject_zero_and_expose_bytes() {
        assert_eq!(WorkerId::new([0; 16]), Err(IdError::Zero("worker")));
        assert_eq!(GenerationId::new([0; 32]), Err(IdError::Zero("generation")));
        let id =
            WorkerId::new([0xab, 0xcd, 1, 2, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 1]).expect("nonzero");
        assert_eq!(id.short_hex(), "abcd0102");
        assert_eq!(id.hex().len(), 32);
        assert_eq!(format!("{id:?}"), "worker(abcd0102..)");
    }

    #[test]
    fn fingerprints_are_deterministic_and_input_sensitive() {
        assert_eq!(RequestFingerprint::of(b"a"), RequestFingerprint::of(b"a"));
        assert_ne!(RequestFingerprint::of(b"a"), RequestFingerprint::of(b"b"));
    }

    /// Callers derive it as well, so it cannot change without them.
    #[test]
    fn the_volume_of_a_fork_follows_from_its_child() {
        let child = InstanceId::new([0xb2; 16]).expect("nonzero");
        assert_eq!(
            VolumeId::of_fork(child).expect("nonzero").hex(),
            "5a17ee897ac441b04062ee9f7c7b2aa7"
        );
    }

    #[test]
    fn lease_generations_are_nonzero_monotonic_and_bounded() {
        assert_eq!(
            LeaseGeneration::new(0),
            Err(IdError::Zero("lease-generation"))
        );
        assert_eq!(LeaseGeneration::FIRST.next().expect("next").get(), 2);
        assert_eq!(
            LeaseGeneration::MAX.next(),
            Err(IdError::GenerationExhausted)
        );
        assert_eq!(
            LeaseGeneration::new(1 << 56),
            Err(IdError::GenerationExhausted)
        );
    }

    #[test]
    fn identities_parse_from_hexadecimal_and_refuse_anything_else() {
        let id = VolumeId::new([0xab; 16]).expect("nonzero");
        assert_eq!(VolumeId::from_hex(&id.hex()), Ok(id));
        assert_eq!(VolumeId::from_hex(&id.hex().to_uppercase()), Ok(id));
        assert_eq!(VolumeId::from_hex("ab"), Err(IdError::Hex("volume")));
        // As long as an identity in bytes, and not to be cut into pairs of them.
        let unaligned = format!("a{}b", "é".repeat(15));
        for text in ["zz".repeat(16), "+f".repeat(16), unaligned] {
            assert_eq!(VolumeId::from_hex(&text), Err(IdError::Hex("volume")));
        }
        assert_eq!(
            VolumeId::from_hex(&"0".repeat(32)),
            Err(IdError::Zero("volume"))
        );
    }
}
