//! Why a ledger operation was refused.

use std::{fmt, io};

use super::RecordKind;
use crate::WorkerId;

/// Why the ledger refused or could not answer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LedgerError {
    /// The directory could not be created or read.
    Open(io::ErrorKind),
    /// A record could not be written or synced.
    Write {
        /// The sequence number.
        seq: u64,
        /// The failure.
        kind: io::ErrorKind,
    },
    /// Another writer owns the sequence number; the ledger is not exclusively owned.
    Contended {
        /// The sequence number.
        seq: u64,
    },
    /// Another process holds the ledger open, so its workers are not this one's to reconcile.
    Owned,
    /// A record could not be read.
    Read(io::ErrorKind),
    /// A record failed its checksum or layout.
    Corrupt {
        /// The sequence number.
        seq: u64,
    },
    /// The record sequence violates the state machine.
    Invariant {
        /// The worker.
        worker: WorkerId,
        /// The offending kind.
        kind: RecordKind,
    },
}

impl fmt::Display for LedgerError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Open(kind) => write!(formatter, "ledger open failed: {kind:?}"),
            Self::Write { seq, kind } => write!(formatter, "record {seq} write failed: {kind:?}"),
            Self::Contended { seq } => write!(formatter, "record {seq} already exists"),
            Self::Owned => formatter.write_str("another process owns the ledger"),
            Self::Read(kind) => write!(formatter, "ledger read failed: {kind:?}"),
            Self::Corrupt { seq } => write!(formatter, "record {seq} is corrupt"),
            Self::Invariant { worker, kind } => {
                write!(
                    formatter,
                    "{worker:?} record {kind:?} violates the state machine"
                )
            }
        }
    }
}

impl std::error::Error for LedgerError {}
