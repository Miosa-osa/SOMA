//! Why a pool could not open.

use std::fmt;

use crate::{LedgerError, LimitsError};

/// Why a pool could not open.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PoolError {
    /// The limits are invalid.
    Limits(LimitsError),
    /// The ledger is unusable.
    Ledger(LedgerError),
}

impl fmt::Display for PoolError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Limits(error) => write!(formatter, "invalid limits: {error}"),
            Self::Ledger(error) => write!(formatter, "ledger: {error}"),
        }
    }
}

impl std::error::Error for PoolError {}
