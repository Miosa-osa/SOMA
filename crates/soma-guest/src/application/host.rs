use crate::Error;

use super::{
    ExtraVolumeRequest, FileRequest, GuestCommand, HoldRequest, OperationId, PtyRequest,
    WorkspaceAction, frame,
};

/// A host-to-guest application message carried by one authenticated record.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum HostMessage {
    /// Commits repair of cloned state under this Instance's authenticated session.
    Prepare {
        /// Identity of this exact Launch operation.
        operation: OperationId,
    },
    /// Executes one bounded direct command after Repair.
    Execute {
        /// Identity of this exact Execute operation.
        operation: OperationId,
        /// Shell-free direct invocation.
        command: GuestCommand,
    },
    /// Asks one bounded filesystem operation of the guest after Repair.
    File {
        /// Identity of this exact operation.
        operation: OperationId,
        /// The bounded request.
        request: FileRequest,
    },
    /// Asks one interactive terminal operation of the guest after Repair.
    Pty {
        /// Identity of this exact operation.
        operation: OperationId,
        /// The bounded request.
        request: PtyRequest,
    },
    /// Changes the mount state of the declared workspace.
    Workspace {
        /// Identity of this exact mount operation.
        operation: OperationId,
        /// Requested change.
        action: WorkspaceAction,
    },
    /// Holds the workload still for a capture, or lets it go again (guest API level 7).
    Hold {
        /// Identity of this exact operation.
        operation: OperationId,
        /// Requested change.
        request: HoldRequest,
    },
    /// Changes the mount state of one declared extra data-volume slot (guest API level 8).
    ExtraVolume {
        /// Identity of this exact mount operation.
        operation: OperationId,
        /// Targeted slot and requested change.
        request: ExtraVolumeRequest,
    },
    /// Requests graceful termination of the guest agent.
    Shutdown {
        /// Identity of this exact Stop operation.
        operation: OperationId,
    },
    /// Asks the guest agent to retire this session and park at the suspension point (ADR 0034,
    /// guest API level 4): running processes are kept, the session and the link are not.
    Suspend {
        /// Identity of this exact Suspend operation.
        operation: OperationId,
    },
    /// Upgrades the session record layer to hardware AES-256-GCM 512 KiB framing (level 9+).
    BulkCipher {
        /// Identity of this exact upgrade operation.
        operation: OperationId,
        /// Fresh 32-byte OS-random key sent inside the Noise session.
        key: [u8; 32],
    },
}

impl HostMessage {
    /// Creates a Repair message.
    #[must_use]
    pub const fn prepare(operation: OperationId) -> Self {
        Self::Prepare { operation }
    }

    /// Creates an Execute message.
    #[must_use]
    pub const fn execute(operation: OperationId, command: GuestCommand) -> Self {
        Self::Execute { operation, command }
    }

    /// Creates one filesystem message.
    #[must_use]
    pub const fn file(operation: OperationId, request: FileRequest) -> Self {
        Self::File { operation, request }
    }

    /// Creates one interactive terminal message.
    #[must_use]
    pub const fn pty(operation: OperationId, request: PtyRequest) -> Self {
        Self::Pty { operation, request }
    }

    /// Creates one extra data-volume mount request.
    #[must_use]
    pub const fn extra_volume(operation: OperationId, request: ExtraVolumeRequest) -> Self {
        Self::ExtraVolume { operation, request }
    }

    /// Creates a graceful Shutdown message.
    #[must_use]
    pub const fn shutdown(operation: OperationId) -> Self {
        Self::Shutdown { operation }
    }

    /// Creates a Suspend message.
    #[must_use]
    pub const fn suspend(operation: OperationId) -> Self {
        Self::Suspend { operation }
    }

    /// Creates a `BulkCipher` upgrade message.
    #[must_use]
    pub const fn bulk_cipher(operation: OperationId, key: [u8; 32]) -> Self {
        Self::BulkCipher { operation, key }
    }

    /// Encodes this message as exactly one authenticated-record payload.
    ///
    /// # Errors
    ///
    /// Returns an error if the message cannot fit one record.
    pub fn encode(&self) -> Result<Vec<u8>, Error> {
        self.encode_with(false)
    }

    /// Encodes this message for a bulk-upgraded AES-256-GCM session (supports 512 KiB chunks).
    pub(crate) fn encode_bulk(&self) -> Result<Vec<u8>, Error> {
        self.encode_with(true)
    }

    fn encode_with(&self, bulk: bool) -> Result<Vec<u8>, Error> {
        let pack = |kind, operation, body: &[u8]| {
            if bulk {
                frame::encode_bulk(kind, operation, body)
            } else {
                frame::encode(kind, operation, body)
            }
        };
        match self {
            Self::Prepare { operation } => pack(frame::Kind::Prepare, *operation, &[]),
            Self::Execute { operation, command } => {
                pack(frame::Kind::Execute, *operation, &command.encode_body())
            }
            Self::File { operation, request } => {
                let body = if bulk {
                    request.encode_body_bulk()
                } else {
                    request.encode_body()
                };
                pack(frame::Kind::File, *operation, &body)
            }
            Self::Pty { operation, request } => {
                pack(frame::Kind::Pty, *operation, &request.encode_body())
            }
            Self::Workspace { operation, action } => {
                pack(frame::Kind::Workspace, *operation, &[*action as u8])
            }
            Self::Hold { operation, request } => {
                pack(frame::Kind::Hold, *operation, &request.encode_body())
            }
            Self::ExtraVolume { operation, request } => {
                pack(frame::Kind::ExtraVolume, *operation, &request.encode_body())
            }
            Self::Shutdown { operation } => pack(frame::Kind::Shutdown, *operation, &[]),
            Self::Suspend { operation } => pack(frame::Kind::Suspend, *operation, &[]),
            Self::BulkCipher { operation, key } => pack(frame::Kind::BulkCipher, *operation, key),
        }
    }

    /// Decodes one exact host message from one authenticated-record payload.
    ///
    /// # Errors
    ///
    /// Returns [`Error::ApplicationMessageRejected`] for every malformed message.
    pub fn decode(encoded: &[u8]) -> Result<Self, Error> {
        Self::decode_frame(frame::decode(encoded)?, false)
    }

    /// Decodes one host message from a bulk-upgraded record payload.
    pub(crate) fn decode_bulk(encoded: &[u8]) -> Result<Self, Error> {
        Self::decode_frame(frame::decode_bulk(encoded)?, true)
    }

    fn decode_frame(decoded: frame::DecodedFrame<'_>, allow_bulk: bool) -> Result<Self, Error> {
        match decoded.kind {
            frame::Kind::Prepare if decoded.body.is_empty() => Ok(Self::prepare(decoded.operation)),
            frame::Kind::Execute => Ok(Self::execute(
                decoded.operation,
                GuestCommand::decode_body(decoded.body)?,
            )),
            frame::Kind::File => {
                let request = if allow_bulk {
                    FileRequest::decode_body_bulk(decoded.body)?
                } else {
                    FileRequest::decode_body(decoded.body)?
                };
                Ok(Self::file(decoded.operation, request))
            }
            frame::Kind::Pty => Ok(Self::pty(
                decoded.operation,
                PtyRequest::decode_body(decoded.body)?,
            )),
            frame::Kind::Workspace => Ok(Self::Workspace {
                operation: decoded.operation,
                action: WorkspaceAction::decode(decoded.body)?,
            }),
            frame::Kind::Hold => Ok(Self::Hold {
                operation: decoded.operation,
                request: HoldRequest::decode(decoded.body)?,
            }),
            frame::Kind::ExtraVolume => Ok(Self::ExtraVolume {
                operation: decoded.operation,
                request: ExtraVolumeRequest::decode(decoded.body)?,
            }),
            frame::Kind::Shutdown if decoded.body.is_empty() => {
                Ok(Self::shutdown(decoded.operation))
            }
            frame::Kind::Suspend if decoded.body.is_empty() => Ok(Self::suspend(decoded.operation)),
            frame::Kind::BulkCipher => {
                let key: [u8; 32] = decoded
                    .body
                    .try_into()
                    .map_err(|_| Error::ApplicationMessageRejected)?;
                Ok(Self::bulk_cipher(decoded.operation, key))
            }
            frame::Kind::Prepare
            | frame::Kind::Shutdown
            | frame::Kind::Suspend
            | frame::Kind::SuspendAck
            | frame::Kind::FileOutcome
            | frame::Kind::RepairComplete
            | frame::Kind::Stdout
            | frame::Kind::Stderr
            | frame::Kind::Terminal
            | frame::Kind::ShutdownAck
            | frame::Kind::WorkspaceOutcome
            | frame::Kind::HoldOutcome
            | frame::Kind::ExtraVolumeOutcome
            | frame::Kind::BulkCipherAck
            | frame::Kind::PtyOutcome => Err(Error::ApplicationMessageRejected),
        }
    }
}
