//! The claim one record states, which is what a replayed Launch is answered from.

use super::{Record, RecordKind};
use crate::{LeaseGeneration, OperationId, RequestFingerprint, WorkerId};

/// One claim as the ledger recorded it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ClaimRecord {
    /// The operation.
    pub operation: OperationId,
    /// The fingerprint.
    pub fingerprint: RequestFingerprint,
    /// The worker.
    pub worker: WorkerId,
    /// The lease generation.
    pub lease_generation: LeaseGeneration,
    /// The claim class code.
    pub class: u8,
}

impl ClaimRecord {
    /// Reads the claim one record states, when it states one.
    pub(super) fn of(record: &Record) -> Option<Self> {
        if record.kind != RecordKind::Claiming {
            return None;
        }
        Some(Self {
            operation: record.operation?,
            fingerprint: record.fingerprint?,
            worker: record.worker,
            lease_generation: record.lease_generation,
            class: record.detail,
        })
    }
}
