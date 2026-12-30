//! Request and outcome types for portable extra data volumes (`VolumeKind::Data`, slots `0..4`).

use std::path::PathBuf;

use crate::{InstanceId, OperationId, RequestFingerprint, VolumeId};

use super::super::repair::RepairReceipt;
use super::super::sidecar::VolumeState;

/// Stages one portable data volume (creating it on first stage) for live attach to `(instance, slot)`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DataVolumeStageRequest {
    /// The operation idempotency key.
    pub operation: OperationId,
    /// The target Instance attaching this data volume.
    pub instance: InstanceId,
    /// The portable data volume identity.
    pub volume: VolumeId,
    /// The request fingerprint under `operation`.
    pub fingerprint: RequestFingerprint,
    /// The extra data-volume slot (`0..4`, mapping to `/dev/vdd..vdg`).
    pub slot: u8,
    /// Whether this attachment is read-only.
    pub read_only: bool,
    /// Provisioned byte size (4 KiB-aligned, 4 MiB..=1 TiB; `0` preserves existing volume size).
    pub size_bytes: u64,
    /// The owning tenant label.
    pub tenant: String,
}

/// Identifies one `(volume, instance, slot, tenant)` binding for commit, abort, or detach.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DataVolumeSlotRequest {
    /// The operation idempotency key.
    pub operation: OperationId,
    /// The Instance holding or staging this data volume.
    pub instance: InstanceId,
    /// The portable data volume identity.
    pub volume: VolumeId,
    /// The request fingerprint under `operation`.
    pub fingerprint: RequestFingerprint,
    /// The extra data-volume slot (`0..4`).
    pub slot: u8,
    /// The owning tenant label.
    pub tenant: String,
}

/// Destroys one detached portable data volume owned by `tenant`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DataVolumeDestroyRequest {
    /// The operation idempotency key.
    pub operation: OperationId,
    /// The portable data volume identity.
    pub volume: VolumeId,
    /// The request fingerprint under `operation`.
    pub fingerprint: RequestFingerprint,
    /// The owning tenant label.
    pub tenant: String,
}

/// What staging one portable data volume hands back to the supervisor.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DataVolumeBinding {
    /// The volume identity.
    pub volume: VolumeId,
    /// The extra data-volume slot (`0..4`).
    pub slot: u8,
    /// Whether this attachment is read-only.
    pub read_only: bool,
    /// Exact provisioned size in bytes.
    pub size_bytes: u64,
    /// Host path to `volume.img`.
    pub path: PathBuf,
    /// Offline repair receipt run before handing out the path.
    pub repair: RepairReceipt,
}

/// One committed or listed portable data-volume attachment.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DataVolumeAttachment {
    /// The volume identity.
    pub volume: VolumeId,
    /// The extra data-volume slot (`0..4`).
    pub slot: u8,
    /// Whether this attachment is read-only.
    pub read_only: bool,
    /// Exact provisioned size in bytes.
    pub size_bytes: u64,
    /// Current state (`Attached` or `Staging`).
    pub state: VolumeState,
    /// Guest block device name (`vdd`..`vdg`).
    pub device: &'static str,
    /// Owning tenant label.
    pub tenant: String,
}
