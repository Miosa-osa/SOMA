//! The CPU tier a create names and its answer states back.
//!
//! The vocabulary is closed. A word this build does not know is refused, never served as the
//! shared tier, so a caller is never given a tier it did not ask for.

use crate::envelope::ApiError;

/// The CPU tier a create names.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CpuTier {
    /// The host's burst policy and the full fair share.
    Shared,
    /// No bursting past the allocation.
    Dedicated,
    /// The host's burst policy and half the fair share under contention (ADR 0092).
    Eco,
}

impl CpuTier {
    /// Reads the `cpu_tier` field; an absent field names no tier and launches as shared.
    ///
    /// # Errors
    ///
    /// Returns a 400 refusal for a word outside the vocabulary.
    pub fn parse(word: Option<&str>) -> Result<Option<Self>, ApiError> {
        match word {
            None => Ok(None),
            Some("shared") => Ok(Some(Self::Shared)),
            Some("dedicated") => Ok(Some(Self::Dedicated)),
            Some("eco") => Ok(Some(Self::Eco)),
            Some(_) => Err(ApiError::invalid(
                "cpu_tier must be \"shared\", \"dedicated\" or \"eco\"",
            )),
        }
    }

    /// The word the create body used and its answer states back.
    #[must_use]
    pub const fn word(self) -> &'static str {
        match self {
            Self::Shared => "shared",
            Self::Dedicated => "dedicated",
            Self::Eco => "eco",
        }
    }
}
