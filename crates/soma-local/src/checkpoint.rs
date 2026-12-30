//! Public result of asking the owning host to capture one running Instance.

mod kept;

use serde::{Deserialize, Serialize};
use soma::{GenerationId, InstanceId, OperationId};

pub use kept::{CheckpointLimits, CheckpointsOf, KeptCheckpoint, TenantCheckpointFailure};

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckpointReceipt {
    pub instance_id: InstanceId,
    pub checkpoint_id: OperationId,
    pub generation_id: GenerationId,
    pub state_digest: String,
    pub memory_digest: String,
    pub memory_bytes: u64,
    pub overlay_bytes: u64,
    pub overlay_digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume: Option<CheckpointVolumeReceipt>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckpointVolumeReceipt {
    pub bytes: u64,
    pub digest: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume_id: Option<String>,
}

/// Destination authorized by the control plane for a cold workspace recovery.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub struct ColdWorkspaceTarget {
    pub tenant: String,
    pub instance: InstanceId,
    pub generation: GenerationId,
    pub volume: String,
    pub operation: OperationId,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckpointFailure {
    NotFound,
    Unsupported,
    /// The capture was refused for a cause none of the named refusals below covers, such as a
    /// device that was not quiescent; it is also what a receipt that does not match answers.
    CaptureRefused,
    Storage,
    Unconfirmed,
    /// The machine is paused, and a capture needs it running. Resume it first.
    ///
    /// The three named refusals were `CaptureRefused` before they had names. A host built before
    /// them still answers `CaptureRefused`, and a client built before them cannot read these, so
    /// it reports the capture as unconfirmed.
    Paused,
    /// The guest kept memory that was plugged after boot, which a checkpoint cannot hold.
    MemoryPlugged,
    /// The machine declares a durable volume that is not attached to it.
    VolumeNotAttached,
    /// One or more extra data volumes are currently attached; detach them before checkpointing.
    ExtraVolumesAttached,
}
