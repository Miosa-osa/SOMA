use std::time::Instant;

use crate::{
    AuthenticatedSession, ControlIo, GuestMessage, HostMessage,
    record::{
        MAX_RECORD_CIPHERTEXT, MIN_RECORD_CIPHERTEXT,
        bulk::{BulkSession, MAX_BULK_CIPHERTEXT, MIN_BULK_CIPHERTEXT},
    },
};

use super::{
    error::{ControlError, ControlFailureClass, ControlStage},
    io::{FrameReadError, OwnedIo},
};

pub(crate) struct AuthChannel<I: ControlIo> {
    pub(crate) io: OwnedIo<I>,
    pub(crate) session: AuthenticatedSession,
    bulk: Option<BulkSession>,
}

impl<I: ControlIo> AuthChannel<I> {
    pub(crate) const fn new(io: OwnedIo<I>, session: AuthenticatedSession) -> Self {
        Self {
            io,
            session,
            bulk: None,
        }
    }

    pub(crate) const fn is_bulk(&self) -> bool {
        self.bulk.is_some()
    }

    /// Transitions this channel permanently from Noise ChaCha20-Poly1305 to AES-256-GCM bulk
    /// framing keyed by `session_key` bound to the Noise handshake transcript.
    pub(crate) fn activate_bulk(&mut self, session_key: &[u8; 32]) -> Result<(), ChannelFailure> {
        if self.bulk.is_some() {
            return Err(ChannelFailure::Protocol);
        }
        let bulk = BulkSession::new(
            session_key,
            self.session.transcript(),
            self.session.is_initiator(),
        )
        .map_err(|_| ChannelFailure::Protocol)?;
        self.bulk = Some(bulk);
        Ok(())
    }

    pub(crate) fn send_host(
        &mut self,
        message: &HostMessage,
        deadline: Instant,
    ) -> Result<(), ChannelFailure> {
        let encoded = if self.bulk.is_some() {
            message.encode_bulk()
        } else {
            message.encode()
        }
        .map_err(|_| ChannelFailure::Protocol)?;
        self.send(&encoded, deadline)
    }

    pub(crate) fn send_guest(
        &mut self,
        message: &GuestMessage,
        deadline: Instant,
    ) -> Result<(), ChannelFailure> {
        let encoded = if self.bulk.is_some() {
            message.encode_bulk()
        } else {
            message.encode()
        }
        .map_err(|_| ChannelFailure::Protocol)?;
        self.send(&encoded, deadline)
    }

    pub(crate) fn receive_host(
        &mut self,
        deadline: Instant,
    ) -> Result<HostMessage, ChannelFailure> {
        let payload = self.receive(deadline)?;
        if self.bulk.is_some() {
            HostMessage::decode_bulk(&payload)
        } else {
            HostMessage::decode(&payload)
        }
        .map_err(|_| ChannelFailure::Protocol)
    }

    pub(crate) fn receive_guest(
        &mut self,
        deadline: Instant,
    ) -> Result<GuestMessage, ChannelFailure> {
        let payload = self.receive(deadline)?;
        if self.bulk.is_some() {
            GuestMessage::decode_bulk(&payload)
        } else {
            GuestMessage::decode(&payload)
        }
        .map_err(|_| ChannelFailure::Protocol)
    }

    pub(crate) fn fail(&mut self, stage: ControlStage, class: ControlFailureClass) -> ControlError {
        self.io.poison_once();
        ControlError::new(stage, class)
    }

    fn send(&mut self, payload: &[u8], deadline: Instant) -> Result<(), ChannelFailure> {
        let record = if let Some(bulk) = &mut self.bulk {
            bulk.seal(payload)
        } else {
            self.session.seal(payload)
        }
        .map_err(|_| ChannelFailure::Protocol)?;
        self.io
            .write_all(&record, deadline)
            .map_err(|()| ChannelFailure::Io)
    }

    fn receive(&mut self, deadline: Instant) -> Result<Vec<u8>, ChannelFailure> {
        if let Some(bulk) = &mut self.bulk {
            let ciphertext =
                match self
                    .io
                    .read_frame_u32(MAX_BULK_CIPHERTEXT, MIN_BULK_CIPHERTEXT, deadline)
                {
                    Ok(ciphertext) => ciphertext,
                    Err(FrameReadError::Io) => return Err(ChannelFailure::Io),
                    Err(FrameReadError::Length) => return Err(ChannelFailure::Protocol),
                };
            return bulk
                .open_in_place(ciphertext)
                .map_err(|_| ChannelFailure::Authentication);
        }
        let record =
            match self
                .io
                .read_frame(MAX_RECORD_CIPHERTEXT, MIN_RECORD_CIPHERTEXT, deadline)
            {
                Ok(record) => record,
                Err(FrameReadError::Io) => return Err(ChannelFailure::Io),
                Err(FrameReadError::Length) => return Err(ChannelFailure::Protocol),
            };
        self.session
            .open(&record)
            .map_err(|_| ChannelFailure::Authentication)
    }
}

#[derive(Clone, Copy)]
pub(crate) enum ChannelFailure {
    Io,
    Authentication,
    Protocol,
}

impl ChannelFailure {
    pub(crate) const fn class(self) -> ControlFailureClass {
        match self {
            Self::Io => ControlFailureClass::Io,
            Self::Authentication => ControlFailureClass::Authentication,
            Self::Protocol => ControlFailureClass::Protocol,
        }
    }
}

pub(crate) fn channel_failure<I: ControlIo>(
    channel: &mut AuthChannel<I>,
    stage: ControlStage,
    failure: ChannelFailure,
) -> ControlError {
    channel.fail(stage, failure.class())
}
