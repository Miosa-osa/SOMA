//! Workspace attach, detach, and binding types for ADR 0053 Step A.

use std::path::PathBuf;

use crate::{GenerationId, InstanceId, OperationId, RequestFingerprint, VolumeId};

use super::super::repair::RepairReceipt;
use super::super::sidecar::VolumeState;

/// The device a Step A volume is bound to, in the order the machine contract names its disks.
pub const VOLUME_DEVICE: &str = "vdc";

/// One attach request, which creates the volume on first attach and is idempotent thereafter.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AttachRequest {
    /// The operation, which is the idempotency key.
    pub operation: OperationId,
    /// The owning Instance.
    pub instance: InstanceId,
    /// The volume.
    pub volume: VolumeId,
    /// The fingerprint of this request under the operation.
    pub fingerprint: RequestFingerprint,
    /// The requested disk class in GiB.
    pub size_class_gib: u32,
    /// The Generation the owning Instance was launched from.
    pub generation: GenerationId,
    /// The owning tenant label.
    pub tenant: String,
}

/// One detach request.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DetachRequest {
    /// The operation, which is the idempotency key.
    pub operation: OperationId,
    /// The owning Instance.
    pub instance: InstanceId,
    /// The volume.
    pub volume: VolumeId,
    /// The fingerprint of this request under the operation.
    pub fingerprint: RequestFingerprint,
}

/// The outcome of one attach.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AttachOutcome {
    /// The volume.
    pub volume: VolumeId,
    /// The device it is bound to.
    pub device: &'static str,
    /// The state after the attach.
    pub state: VolumeState,
    /// The repair receipt, when a repair ran.
    pub repair: Option<RepairReceipt>,
}

/// What a start needs to bind one Instance's volume to the machine that will serve it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VolumeBinding {
    /// The volume bound to the Instance.
    pub volume: VolumeId,
    /// The file the machine binds over its placeholder.
    pub path: PathBuf,
    /// The disk class the volume was created with.
    pub size_class_gib: u32,
    /// The repair this start ran on the detached file.
    pub repair: RepairReceipt,
}

/// The outcome of one detach.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DetachOutcome {
    /// The volume.
    pub volume: VolumeId,
    /// The state after the detach.
    pub state: VolumeState,
}
