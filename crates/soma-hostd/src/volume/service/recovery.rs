//! What a volume is copied, imported or restored from.

use std::path::PathBuf;

use super::AttachRequest;
use crate::{GenerationId, InstanceId, OperationId, RequestFingerprint, VolumeId};

/// A broker-authorized copy of a saved volume into a distinct recovery Instance.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CheckpointVolumeRequest {
    /// The Instance that owns the captured workspace.
    pub source: InstanceId,
    /// The new Instance that will own the independent recovery workspace.
    pub destination: InstanceId,
    /// The checkpoint containing the source disk.
    pub checkpoint: OperationId,
    /// The certified Generation used by both Instances.
    pub generation: GenerationId,
    /// The block digest certified by the checkpoint manifest.
    pub digest: RequestFingerprint,
}

/// A broker-authorized replacement of the already-owned workspace of a stopped Instance.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WorkspaceRestoreRequest {
    /// The checkpoint and its verified block digest.
    pub checkpoint: CheckpointVolumeRequest,
    /// The idempotency key of this restore, distinct from the checkpoint capture.
    pub operation: OperationId,
    /// The original workspace named by the restore authorization.
    pub volume: VolumeId,
}

/// A broker-authorized workspace import into an empty destination volume.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WorkspaceImportRequest {
    /// The Instance whose backup contains the disk.
    pub source: InstanceId,
    /// The checkpoint containing the source disk.
    pub checkpoint: OperationId,
    /// The block digest certified by the backup receipt.
    pub digest: RequestFingerprint,
    /// The destination Instance, volume, tenant, and Generation.
    pub destination: AttachRequest,
}

/// A verified writable copy of the checkpoint disk, before assigning it to the guest.
pub struct CheckpointVolumeBinding {
    /// The recovery volume's identity.
    pub volume: VolumeId,
    /// The independent backing file on the encrypted data mount.
    pub path: PathBuf,
    /// The class in GiB.
    pub size_class_gib: u32,
}
