//! The bounded typed daemon protocol carried in `SOCK_SEQPACKET` frames.
//!
//! One request frame produces one reply frame; no frame carries a path, a descriptor number,
//! or free text, and every failure is a stable code.

mod reply;
mod request;

use std::fmt;

pub use reply::{DataVolumeEntry, Reply};
pub use request::{AttachFrame, DetachFrame, LaunchFrame, Request};

use soma_netd::MAX_ENCODED_INTENT;

use crate::volume::{EXTRA_VOLUME_SLOTS, MAX_TENANT_BYTES};
use crate::{ClaimError, InstanceError, LifecycleError, TransferFailure, VolumeError};

/// The largest launch frame: discriminant, operation, instance, CID, deadline, launch material,
/// and an encoded network intent.
const LAUNCH_FRAME_MAX: usize = 1 + 16 + 16 + 4 + 8 + 32 + MAX_ENCODED_INTENT;

/// The largest volume frame: discriminant, operation, instance, volume, fingerprint, size class,
/// generation, a bounded tenant label, and the source checkpoint identity and digest.
pub const MAX_VOLUME_FRAME: usize = 1 + 16 + 16 + 16 + 32 + 4 + 32 + 2 + MAX_TENANT_BYTES + 64;

/// The largest data-volume listing reply: discriminant, count, and up to [`EXTRA_VOLUME_SLOTS`]
/// attached entries carrying volume, slot, read-only flag, byte size, state, and tenant label.
const DATA_LIST_FRAME_MAX: usize =
    1 + 1 + (EXTRA_VOLUME_SLOTS as usize) * (16 + 1 + 1 + 8 + 1 + 2 + MAX_TENANT_BYTES);

const fn max_usize(a: usize, b: usize) -> usize {
    if a > b { a } else { b }
}

/// The largest request or reply frame.
pub const MAX_FRAME: usize = max_usize(
    max_usize(MAX_VOLUME_FRAME, LAUNCH_FRAME_MAX),
    DATA_LIST_FRAME_MAX,
);

/// The version of this frame protocol.
///
/// No frame carries it. A host runs this daemon and every client of it from one release, and a
/// frame this build does not know is answered with [`FailureCode::Protocol`] rather than guessed
/// at, so a mixed pair fails closed. The number names the frame layout in `--version` and in the
/// compatibility table of `docs/product/reference/versioning.md`, and it changes whenever a frame's layout does.
pub const PROTOCOL_VERSION: u16 = 7;

const CLAIM_HEADER: usize = 1 + 16 + 16 + 4 + 8 + 32;

/// A malformed frame.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ProtocolError(pub &'static str);

impl fmt::Display for ProtocolError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "protocol error: {}", self.0)
    }
}

impl std::error::Error for ProtocolError {}

/// Stable failure codes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u16)]
pub enum FailureCode {
    /// Malformed frame.
    Protocol = 1,
    /// Pool exhausted.
    Exhausted = 2,
    /// Bounded structure full.
    Overloaded = 3,
    /// Changed intent under a replayed operation, or a second operation presenting an
    /// Instance identity that is already owned.
    Conflict = 4,
    /// Claim deadline.
    Deadline = 5,
    /// Ledger failure.
    Ledger = 6,
    /// Construction failure.
    Construction = 7,
    /// Transfer failure.
    Transfer = 8,
    /// Unknown worker or Instance.
    Unknown = 9,
    /// Wrong phase.
    Phase = 10,
    /// Internal invariant.
    Invariant = 11,
    /// A capacity gate refused the Instance.
    Capacity = 12,
    /// The operation's worker was destroyed; its Launch did not succeed.
    /// It also answers an operation that ended too long ago for its outcome to be on record.
    Terminated = 13,
    /// The volume id names no sidecar and no file.
    VolumeMissing = 14,
    /// The volume is already attached to a different Instance, or a delete is in progress.
    VolumeBusy = 15,
    /// The offline repair could not make the volume consistent.
    VolumeFsckFailed = 16,
    /// The volume needs a repair the automatic policy refuses to make.
    VolumeRepairRefused = 17,
    /// The host has no encrypted data mount, or the volume's key could not be made or removed.
    VolumeEncryption = 18,
    /// The requested class does not fit the volume, or its geometry disagrees with the sidecar.
    VolumeGeometry = 19,
    /// A destroy named an Instance the volume is not bound to; the volume is unchanged.
    VolumeInstanceMismatch = 20,
    /// The caller's tenant does not own this volume.
    VolumeWrongTenant = 21,
    /// The data volume or target extra-volume slot is already attached.
    VolumeAlreadyAttached = 22,
    /// A workspace operation addressed a portable data volume, or vice versa.
    VolumeWrongKind = 23,
    /// The requested extra data-volume slot is outside `0..4`.
    VolumeInvalidSlot = 24,
}

impl FailureCode {
    /// Returns the code one wire value names, or `None` when this build does not know it.
    ///
    /// An unknown code is answered with `None` rather than a catch-all variant so that a
    /// client serving an older vocabulary reports the number it actually received instead of
    /// collapsing a refusal it has never seen into one it has.
    #[must_use]
    pub const fn from_wire(value: u16) -> Option<Self> {
        match value {
            1 => Some(Self::Protocol),
            2 => Some(Self::Exhausted),
            3 => Some(Self::Overloaded),
            4 => Some(Self::Conflict),
            5 => Some(Self::Deadline),
            6 => Some(Self::Ledger),
            7 => Some(Self::Construction),
            8 => Some(Self::Transfer),
            9 => Some(Self::Unknown),
            10 => Some(Self::Phase),
            11 => Some(Self::Invariant),
            12 => Some(Self::Capacity),
            13 => Some(Self::Terminated),
            14 => Some(Self::VolumeMissing),
            15 => Some(Self::VolumeBusy),
            16 => Some(Self::VolumeFsckFailed),
            17 => Some(Self::VolumeRepairRefused),
            18 => Some(Self::VolumeEncryption),
            19 => Some(Self::VolumeGeometry),
            20 => Some(Self::VolumeInstanceMismatch),
            21 => Some(Self::VolumeWrongTenant),
            22 => Some(Self::VolumeAlreadyAttached),
            23 => Some(Self::VolumeWrongKind),
            24 => Some(Self::VolumeInvalidSlot),
            _ => None,
        }
    }
}

/// Maps a volume refusal onto its code.
#[must_use]
pub const fn volume_failure_code(error: &VolumeError) -> FailureCode {
    match error {
        VolumeError::Missing(_) => FailureCode::VolumeMissing,
        VolumeError::Busy(_) => FailureCode::VolumeBusy,
        VolumeError::FsckFailed(_) => FailureCode::VolumeFsckFailed,
        VolumeError::RepairRefused(_) => FailureCode::VolumeRepairRefused,
        VolumeError::Encryption(_) => FailureCode::VolumeEncryption,
        VolumeError::Geometry(_) => FailureCode::VolumeGeometry,
        VolumeError::ChangedIntent => FailureCode::Conflict,
        VolumeError::Ledger(_) => FailureCode::Ledger,
        VolumeError::Capacity(_) => FailureCode::Capacity,
        VolumeError::InstanceMismatch(_) => FailureCode::VolumeInstanceMismatch,
        VolumeError::WrongTenant(_) => FailureCode::VolumeWrongTenant,
        VolumeError::AlreadyAttached(_) => FailureCode::VolumeAlreadyAttached,
        VolumeError::WrongKind(_) => FailureCode::VolumeWrongKind,
        VolumeError::InvalidSlot(_) => FailureCode::VolumeInvalidSlot,
    }
}

/// Maps a claim failure onto its code.
#[must_use]
pub const fn claim_failure_code(error: &ClaimError) -> FailureCode {
    match error {
        ClaimError::Exhausted(_) => FailureCode::Exhausted,
        ClaimError::Capacity(_) => FailureCode::Capacity,
        ClaimError::Overloaded(_) => FailureCode::Overloaded,
        ClaimError::OperationConflict { .. } => FailureCode::Conflict,
        ClaimError::Retired { .. } => FailureCode::Terminated,
        ClaimError::Deadline { .. } => FailureCode::Deadline,
        ClaimError::Ledger(_) => FailureCode::Ledger,
        ClaimError::Construction(_) => FailureCode::Construction,
        ClaimError::MissingPayload(_) => FailureCode::Invariant,
    }
}

/// Maps a transfer failure onto its code.
#[must_use]
pub const fn transfer_failure_code(_failure: &TransferFailure) -> FailureCode {
    FailureCode::Transfer
}

/// Maps a lifecycle failure onto its code.
#[must_use]
pub const fn lifecycle_failure_code(error: &LifecycleError) -> FailureCode {
    match error {
        LifecycleError::Unknown(_) => FailureCode::Unknown,
        LifecycleError::Phase { .. } => FailureCode::Phase,
        LifecycleError::Start(_) => FailureCode::Transfer,
        LifecycleError::Ledger(_) => FailureCode::Ledger,
        LifecycleError::State(_) => FailureCode::Invariant,
    }
}

/// Maps an Instance lifecycle refusal onto its code.
///
/// An Instance refusal reuses the allocator's codes wherever it means the same thing, so a
/// client learns one vocabulary: a claim, transfer, or lifecycle refusal keeps the code the
/// worker operation would have returned.
#[must_use]
pub const fn instance_failure_code(error: &InstanceError) -> FailureCode {
    match error {
        InstanceError::Claim(error) => claim_failure_code(error),
        InstanceError::Transfer(failure) => transfer_failure_code(failure),
        InstanceError::Occupied { .. } => FailureCode::Conflict,
        InstanceError::Terminated(_) => FailureCode::Terminated,
        InstanceError::Unknown(_) => FailureCode::Unknown,
        InstanceError::Lifecycle(error) => lifecycle_failure_code(error),
        InstanceError::Ledger(_) => FailureCode::Ledger,
    }
}

/// Returns the wire value of a failure code.
#[must_use]
pub const fn failure_code(code: FailureCode) -> u16 {
    code as u16
}

pub(super) fn array<const N: usize>(slice: &[u8]) -> [u8; N] {
    let mut out = [0; N];
    out.copy_from_slice(slice);
    out
}

#[cfg(test)]
mod tests;
