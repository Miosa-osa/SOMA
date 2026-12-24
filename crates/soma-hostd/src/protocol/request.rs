//! Client request frames.
//!
//! Two families share one socket. Claim, Release, Inspect, and Reconcile address workers and
//! are the allocator's own contract. Launch, Get, List, and Destroy address Instances and are
//! the lifecycle contract of ADR 0031: they name an Instance, never a worker, so a client can
//! address a Machine it did not create and could not name a host resource if it tried.

mod volumes;

use soma_netd::NetworkIntent;

use super::{CLAIM_HEADER, MAX_FRAME, ProtocolError, array};
use crate::volume::{CheckpointVolumeRequest, WorkspaceImportRequest, WorkspaceRestoreRequest};
use crate::{InstanceId, LaunchMaterialHandle, OperationId, VolumeId, WorkerId};

pub use volumes::{AttachFrame, DetachFrame};

/// Everything one Launch or Claim binds to.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LaunchFrame {
    /// The operation.
    pub operation: OperationId,
    /// The Instance.
    pub instance: InstanceId,
    /// The vsock CID.
    pub vsock_cid: u32,
    /// Nanoseconds the Instance may live.
    pub deadline_nanos: u64,
    /// The sealed launch material.
    pub launch_material: LaunchMaterialHandle,
    /// The admitted network intent.
    pub intent: NetworkIntent,
}

impl LaunchFrame {
    pub(super) fn encode_into(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(self.operation.as_bytes());
        out.extend_from_slice(self.instance.as_bytes());
        out.extend_from_slice(&self.vsock_cid.to_be_bytes());
        out.extend_from_slice(&self.deadline_nanos.to_be_bytes());
        out.extend_from_slice(self.launch_material.as_bytes());
        out.extend_from_slice(&self.intent.encode());
    }

    pub(super) fn decode(bytes: &[u8]) -> Result<Self, ProtocolError> {
        if bytes.len() <= CLAIM_HEADER {
            return Err(ProtocolError("request"));
        }
        Ok(Self {
            operation: OperationId::new(array(&bytes[1..17]))
                .map_err(|_| ProtocolError("operation"))?,
            instance: InstanceId::new(array(&bytes[17..33]))
                .map_err(|_| ProtocolError("instance"))?,
            vsock_cid: u32::from_be_bytes(array(&bytes[33..37])),
            deadline_nanos: u64::from_be_bytes(array(&bytes[37..45])),
            launch_material: LaunchMaterialHandle::new(array(&bytes[45..77]))
                .map_err(|_| ProtocolError("launch material"))?,
            intent: NetworkIntent::decode(&bytes[CLAIM_HEADER..])
                .map_err(|_| ProtocolError("intent"))?,
        })
    }
}

/// One client request.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Request {
    /// Claim one sterile worker and transfer fresh authority for the Instance.
    Claim(LaunchFrame),
    /// Release one assigned or running worker.
    Release {
        /// The worker.
        worker: WorkerId,
    },
    /// Inspect one worker.
    Inspect {
        /// The worker.
        worker: WorkerId,
    },
    /// Reconcile the ledger.
    Reconcile,
    /// Launch one Instance the Host Runtime owns until a terminal operation.
    Launch(LaunchFrame),
    /// Look one live Instance up by its exact identity.
    Get {
        /// The Instance.
        instance: InstanceId,
    },
    /// List one bounded page of live Instances after `after` in identity order.
    List {
        /// The last identity of the previous page, or `None` for the first page.
        after: Option<InstanceId>,
    },
    /// Destroy one Instance; the operation is idempotent.
    Destroy {
        /// The Instance.
        instance: InstanceId,
    },
    /// Attach the durable data volume to one Instance, creating it on the first attach.
    VolumeAttach(AttachFrame),
    /// Detach the durable data volume from one Instance, keeping its file.
    VolumeDetach(DetachFrame),
    /// Destroy the durable data volume, unlinking its file and its data key.
    VolumeDestroy(DetachFrame),
    /// Read one volume's sidecar projection back; it carries no request body.
    VolumeRead {
        /// The volume.
        volume: VolumeId,
    },
    /// Open the volume attached to one Instance for the start that is binding a machine to it.
    ///
    /// The Instance is named rather than the volume, because the caller of a start knows which
    /// Instance it is starting and not which volume the host gave it.
    VolumeOpen {
        /// The Instance.
        instance: InstanceId,
    },
    /// Read which volume one Instance owns, without touching its state.
    ///
    /// A stop needs the identity of the volume it is detaching, and reading it must not attach
    /// one to find out.
    VolumeOwned {
        /// The Instance.
        instance: InstanceId,
    },
    /// Copy a certified checkpoint disk for a distinct Instance.
    VolumeCloneCheckpoint(CheckpointVolumeRequest),
    /// Prepare the already-owned disk for a hot attach without publishing the binding.
    WorkspaceStage(AttachFrame),
    /// Publish an attachment after the authenticated guest mounted the disk.
    WorkspaceCommit(AttachFrame),
    /// Check ownership and operation intent before the guest is asked to unmount.
    WorkspaceAdmitDetach(DetachFrame),
    /// Stage the checkpoint disk under the Instance restore lease.
    WorkspaceRestoreStage(WorkspaceRestoreRequest),
    /// Make the staged disk active after authenticated guest readiness.
    WorkspaceRestorePublish(WorkspaceRestoreRequest),
    /// Discard a staged disk after a failed restore.
    WorkspaceRestoreAbort(WorkspaceRestoreRequest),
    /// Rolls back an exact unfinished broker restore after confirmed worker teardown.
    WorkspaceRestoreReconcile(WorkspaceRestoreRequest),
    /// Import a verified backup into an empty detached workspace.
    WorkspaceImport(WorkspaceImportRequest),
    /// Read whether the volume store would accept a new volume; an older daemon answers `Protocol`.
    VolumeStoreRead,
}

impl Request {
    /// Encodes the request.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(MAX_FRAME);
        match self {
            Self::Claim(frame) => {
                out.push(1);
                frame.encode_into(&mut out);
            }
            Self::Release { worker } => {
                out.push(2);
                out.extend_from_slice(worker.as_bytes());
            }
            Self::Inspect { worker } => {
                out.push(3);
                out.extend_from_slice(worker.as_bytes());
            }
            Self::Reconcile => out.push(4),
            Self::Launch(frame) => {
                out.push(5);
                frame.encode_into(&mut out);
            }
            Self::List { after } => {
                out.push(7);
                match after {
                    Some(instance) => {
                        out.push(1);
                        out.extend_from_slice(instance.as_bytes());
                    }
                    None => out.push(0),
                }
            }
            Self::VolumeAttach(frame) => {
                out.push(9);
                frame.encode_into(&mut out);
            }
            Self::VolumeDetach(frame) => {
                out.push(10);
                frame.encode_into(&mut out);
            }
            Self::VolumeDestroy(frame) => {
                out.push(11);
                frame.encode_into(&mut out);
            }
            Self::VolumeRead { volume } => {
                out.push(12);
                out.extend_from_slice(volume.as_bytes());
            }
            Self::Get { instance }
            | Self::Destroy { instance }
            | Self::VolumeOpen { instance }
            | Self::VolumeOwned { instance } => {
                out.push(match self {
                    Self::Get { .. } => 6,
                    Self::Destroy { .. } => 8,
                    Self::VolumeOpen { .. } => 13,
                    _ => 14,
                });
                out.extend_from_slice(instance.as_bytes());
            }
            Self::WorkspaceStage(frame) => {
                out.push(16);
                frame.encode_into(&mut out);
            }
            Self::WorkspaceCommit(frame) => {
                out.push(17);
                frame.encode_into(&mut out);
            }
            Self::WorkspaceAdmitDetach(frame) => {
                out.push(18);
                frame.encode_into(&mut out);
            }
            Self::WorkspaceRestoreStage(frame)
            | Self::WorkspaceRestorePublish(frame)
            | Self::WorkspaceRestoreAbort(frame)
            | Self::WorkspaceRestoreReconcile(frame) => {
                out.push(match self {
                    Self::WorkspaceRestoreStage(_) => 19,
                    Self::WorkspaceRestorePublish(_) => 20,
                    Self::WorkspaceRestoreAbort(_) => 21,
                    _ => 22,
                });
                volumes::encode_restore(frame, &mut out);
            }
            Self::WorkspaceImport(frame) => {
                out.push(23);
                volumes::encode_import(frame, &mut out);
            }
            Self::VolumeStoreRead => out.push(24),
            Self::VolumeCloneCheckpoint(frame) => {
                out.push(15);
                volumes::encode_checkpoint(frame, &mut out);
            }
        }
        out
    }

    /// Decodes one exact request frame.
    ///
    /// # Errors
    ///
    /// Returns [`ProtocolError`] for any malformed frame.
    pub fn decode(bytes: &[u8]) -> Result<Self, ProtocolError> {
        if bytes.is_empty() || bytes.len() > MAX_FRAME {
            return Err(ProtocolError("frame length"));
        }
        let worker = || WorkerId::new(array(&bytes[1..17])).map_err(|_| ProtocolError("worker"));
        let instance =
            || InstanceId::new(array(&bytes[1..17])).map_err(|_| ProtocolError("instance"));
        match (bytes[0], bytes.len()) {
            (1, _) => LaunchFrame::decode(bytes).map(Self::Claim),
            (2, 17) => Ok(Self::Release { worker: worker()? }),
            (3, 17) => Ok(Self::Inspect { worker: worker()? }),
            (4, 1) => Ok(Self::Reconcile),
            (5, _) => LaunchFrame::decode(bytes).map(Self::Launch),
            (6, 17) => Ok(Self::Get {
                instance: instance()?,
            }),
            (7, 2) if bytes[1] == 0 => Ok(Self::List { after: None }),
            (7, 18) if bytes[1] == 1 => Ok(Self::List {
                after: Some(
                    InstanceId::new(array(&bytes[2..18])).map_err(|_| ProtocolError("instance"))?,
                ),
            }),
            (8, 17) => Ok(Self::Destroy {
                instance: instance()?,
            }),
            (9, _) => AttachFrame::decode(bytes).map(Self::VolumeAttach),
            (10, _) => DetachFrame::decode(bytes).map(Self::VolumeDetach),
            (11, _) => DetachFrame::decode(bytes).map(Self::VolumeDestroy),
            (12, 17) => Ok(Self::VolumeRead {
                volume: VolumeId::new(array(&bytes[1..17])).map_err(|_| ProtocolError("volume"))?,
            }),
            (13, 17) => Ok(Self::VolumeOpen {
                instance: instance()?,
            }),
            (14, 17) => Ok(Self::VolumeOwned {
                instance: instance()?,
            }),
            (15, _) => volumes::decode_checkpoint(bytes).map(Self::VolumeCloneCheckpoint),
            (16, _) => AttachFrame::decode(bytes).map(Self::WorkspaceStage),
            (17, _) => AttachFrame::decode(bytes).map(Self::WorkspaceCommit),
            (18, _) => DetachFrame::decode(bytes).map(Self::WorkspaceAdmitDetach),
            (19, _) => volumes::decode_restore(bytes).map(Self::WorkspaceRestoreStage),
            (20, _) => volumes::decode_restore(bytes).map(Self::WorkspaceRestorePublish),
            (21, _) => volumes::decode_restore(bytes).map(Self::WorkspaceRestoreAbort),
            (22, _) => volumes::decode_restore(bytes).map(Self::WorkspaceRestoreReconcile),
            (23, _) => volumes::decode_import(bytes).map(Self::WorkspaceImport),
            (24, 1) => Ok(Self::VolumeStoreRead),
            _ => Err(ProtocolError("request")),
        }
    }
}
