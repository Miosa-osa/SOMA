//! Negotiated Guest API level 9+ upgrade to hardware-accelerated AES-256-GCM 512 KiB framing.

use zeroize::Zeroizing;

use crate::{GuestMessage, HostMessage, resolver};

use super::super::{
    channel::channel_failure,
    deadline,
    error::{ControlError, ControlFailureClass, ControlStage},
};
use super::{GuestApi, HostControlIo, RepairedHostControl, fresh_operation, message_operation};

impl<I: HostControlIo> RepairedHostControl<I> {
    /// Whether this session has upgraded to AES-256-GCM 512 KiB bulk framing.
    #[must_use]
    pub const fn is_bulk_cipher(&self) -> bool {
        self.channel.is_bulk()
    }

    /// Upgrades an authenticated Noise session to hardware-accelerated AES-256-GCM bulk framing.
    ///
    /// Strictly gated on [`GuestApi::has_bulk_files`] (level 9+): calling this on an unprobed
    /// session or a level 8 (`v12`) guest fails locally as a lifecycle error before any wire bytes
    /// are sent. Idempotent once already active.
    ///
    /// # Errors
    ///
    /// Returns a redacted `File` error after poisoning the transport exactly once.
    pub fn enable_bulk_cipher(mut self) -> Result<Self, ControlError> {
        if self.channel.is_bulk() {
            return Ok(self);
        }
        if !self.api.is_some_and(GuestApi::has_bulk_files) {
            return Err(self
                .channel
                .fail(ControlStage::File, ControlFailureClass::Lifecycle));
        }
        let Some(operation) = fresh_operation() else {
            return Err(self
                .channel
                .fail(ControlStage::File, ControlFailureClass::Io));
        };
        if !self.operations.reserve(operation) {
            return Err(self
                .channel
                .fail(ControlStage::File, ControlFailureClass::Lifecycle));
        }
        let mut key = Zeroizing::new([0_u8; 32]);
        if resolver::fill_os_random(key.as_mut()).is_err() {
            return Err(self
                .channel
                .fail(ControlStage::File, ControlFailureClass::Io));
        }
        let deadline = deadline::file();
        if let Err(failure) = self
            .channel
            .send_host(&HostMessage::bulk_cipher(operation, *key), deadline)
        {
            return Err(channel_failure(
                &mut self.channel,
                ControlStage::File,
                failure,
            ));
        }
        let response = match self.channel.receive_guest(deadline) {
            Ok(message) => message,
            Err(failure) => {
                return Err(channel_failure(
                    &mut self.channel,
                    ControlStage::File,
                    failure,
                ));
            }
        };
        if message_operation(&response) != operation {
            return Err(self
                .channel
                .fail(ControlStage::File, ControlFailureClass::Protocol));
        }
        match response {
            GuestMessage::BulkCipherAck { .. } => {
                if let Err(failure) = self.channel.activate_bulk(&key) {
                    return Err(channel_failure(
                        &mut self.channel,
                        ControlStage::File,
                        failure,
                    ));
                }
                Ok(self)
            }
            _ => Err(self
                .channel
                .fail(ControlStage::File, ControlFailureClass::Lifecycle)),
        }
    }
}
