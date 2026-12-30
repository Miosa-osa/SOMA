//! Encoding and decoding client request frames.

use super::data_volumes;
use super::launch::LaunchFrame;
use super::volumes::{self, AttachFrame, DetachFrame};
use super::{MAX_FRAME, ProtocolError, Request, array};
use crate::{InstanceId, OperationId, VolumeId, WorkerId};

impl Request {
    /// Encodes the request.
    #[allow(
        clippy::too_many_lines,
        reason = "one match table encodes every protocol request tag in order"
    )]
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(MAX_FRAME);
        match self {
            Self::Claim(frame) => {
                out.push(1);
                frame.encode_into(&mut out);
            }
            Self::Release { worker } | Self::Inspect { worker } => {
                out.push(if matches!(self, Self::Release { .. }) {
                    2
                } else {
                    3
                });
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
            | Self::VolumeOwned { instance }
            | Self::DataVolumeListForInstance { instance } => {
                out.push(match self {
                    Self::Get { .. } => 6,
                    Self::Destroy { .. } => 8,
                    Self::VolumeOpen { .. } => 13,
                    Self::VolumeOwned { .. } => 14,
                    _ => 32,
                });
                out.extend_from_slice(instance.as_bytes());
            }
            Self::VolumeCloneCheckpoint(frame) => {
                out.push(15);
                volumes::encode_checkpoint(frame, &mut out);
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
            Self::WorkspaceRestoreSettle {
                instance,
                operation,
            } => volumes::encode_operation(25, *instance, *operation, &mut out),
            Self::WorkspaceRestoreAnswered {
                instance,
                operation,
            } => volumes::encode_operation(26, *instance, *operation, &mut out),
            Self::DataVolumeStage(request) => data_volumes::encode_stage(request, &mut out),
            Self::DataVolumeCommit(request) => data_volumes::encode_slot(28, request, &mut out),
            Self::DataVolumeAbort(request) => data_volumes::encode_slot(29, request, &mut out),
            Self::DataVolumeDetach(request) => data_volumes::encode_slot(30, request, &mut out),
            Self::DataVolumeDestroy(request) => data_volumes::encode_destroy(request, &mut out),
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
        let operation =
            || OperationId::new(array(&bytes[17..33])).map_err(|_| ProtocolError("operation"));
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
            (25, 33) => Ok(Self::WorkspaceRestoreSettle {
                instance: instance()?,
                operation: operation()?,
            }),
            (26, 33) => Ok(Self::WorkspaceRestoreAnswered {
                instance: instance()?,
                operation: operation()?,
            }),
            (27, _) => data_volumes::decode_stage(bytes).map(Self::DataVolumeStage),
            (28, _) => data_volumes::decode_slot(bytes).map(Self::DataVolumeCommit),
            (29, _) => data_volumes::decode_slot(bytes).map(Self::DataVolumeAbort),
            (30, _) => data_volumes::decode_slot(bytes).map(Self::DataVolumeDetach),
            (31, _) => data_volumes::decode_destroy(bytes).map(Self::DataVolumeDestroy),
            (32, 17) => Ok(Self::DataVolumeListForInstance {
                instance: instance()?,
            }),
            _ => Err(ProtocolError("request")),
        }
    }
}
