//! Authenticated extra data-volume mount and unmount requests (`GUEST_API_LEVEL >= 8`).

use crate::{ExtraVolumeOutcome, ExtraVolumeRequest, ExtraVolumeStatus, GuestMessage, HostMessage};

use super::super::{
    channel::channel_failure,
    deadline,
    error::{ControlError, ControlFailureClass, ControlStage},
};
use super::{GuestApi, HostControlIo, RepairedHostControl, fresh_operation, message_operation};

impl<I: HostControlIo> RepairedHostControl<I> {
    /// Issues one extra data-volume mount transition and returns the guest's structured outcome.
    ///
    /// A guest that did not report API level 8 or higher is never sent the level 8 tag and is
    /// answered locally with [`ExtraVolumeStatus::Unsupported`] without poisoning the session.
    ///
    /// # Errors
    ///
    /// Returns a redacted `ExtraVolume` error after poisoning the transport exactly once.
    pub fn extra_volume(
        mut self,
        request: ExtraVolumeRequest,
    ) -> Result<(Self, ExtraVolumeOutcome), ControlError> {
        let slot = request.slot();
        if !self.api.is_some_and(GuestApi::has_extra_volumes) {
            return Ok((self, request.outcome(ExtraVolumeStatus::Unsupported)));
        }
        let Some(operation) = fresh_operation() else {
            return Err(self
                .channel
                .fail(ControlStage::ExtraVolume, ControlFailureClass::Io));
        };
        if !self.operations.reserve(operation) {
            return Err(self
                .channel
                .fail(ControlStage::ExtraVolume, ControlFailureClass::Lifecycle));
        }
        let deadline = deadline::flush();
        if let Err(failure) = self
            .channel
            .send_host(&HostMessage::extra_volume(operation, request), deadline)
        {
            return Err(channel_failure(
                &mut self.channel,
                ControlStage::ExtraVolume,
                failure,
            ));
        }
        let response = match self.channel.receive_guest(deadline) {
            Ok(message) => message,
            Err(failure) => {
                return Err(channel_failure(
                    &mut self.channel,
                    ControlStage::ExtraVolume,
                    failure,
                ));
            }
        };
        if message_operation(&response) != operation {
            return Err(self
                .channel
                .fail(ControlStage::ExtraVolume, ControlFailureClass::Protocol));
        }
        match response {
            GuestMessage::ExtraVolumeOutcome { outcome, .. } if outcome.slot() == slot => {
                Ok((self, outcome))
            }
            GuestMessage::ExtraVolumeOutcome { .. } => Err(self
                .channel
                .fail(ControlStage::ExtraVolume, ControlFailureClass::Protocol)),
            GuestMessage::Stdout { .. }
            | GuestMessage::Stderr { .. }
            | GuestMessage::Terminal { .. }
            | GuestMessage::RepairComplete { .. }
            | GuestMessage::SuspendAck { .. }
            | GuestMessage::ShutdownAck { .. }
            | GuestMessage::FileOutcome { .. }
            | GuestMessage::WorkspaceOutcome { .. }
            | GuestMessage::HoldOutcome { .. }
            | GuestMessage::BulkCipherAck { .. }
            | GuestMessage::PtyOutcome { .. } => Err(self
                .channel
                .fail(ControlStage::ExtraVolume, ControlFailureClass::Lifecycle)),
        }
    }

    /// Mounts extra data-volume `slot` (`0..4`) at `/mnt/volumes/<slot>`, read-write or read-only.
    ///
    /// An out-of-range slot returns [`ExtraVolumeStatus::InvalidSlot`] locally without sending
    /// any frame; a guest below API level 8 returns [`ExtraVolumeStatus::Unsupported`].
    ///
    /// # Errors
    ///
    /// Returns a redacted `ExtraVolume` error after poisoning the transport exactly once.
    pub fn mount_extra_volume(
        self,
        slot: u8,
        read_only: bool,
    ) -> Result<(Self, ExtraVolumeStatus), ControlError> {
        let Ok(request) = ExtraVolumeRequest::mount(slot, read_only) else {
            return Ok((self, ExtraVolumeStatus::InvalidSlot));
        };
        let (host, outcome) = self.extra_volume(request)?;
        Ok((host, outcome.status()))
    }

    /// Flushes and unmounts extra data-volume `slot` (`0..4`) from `/mnt/volumes/<slot>`.
    ///
    /// An out-of-range slot returns [`ExtraVolumeStatus::InvalidSlot`] locally without sending
    /// any frame; a guest below API level 8 returns [`ExtraVolumeStatus::Unsupported`].
    ///
    /// # Errors
    ///
    /// Returns a redacted `ExtraVolume` error after poisoning the transport exactly once.
    pub fn unmount_extra_volume(self, slot: u8) -> Result<(Self, ExtraVolumeStatus), ControlError> {
        let Ok(request) = ExtraVolumeRequest::unmount(slot) else {
            return Ok((self, ExtraVolumeStatus::InvalidSlot));
        };
        let (host, outcome) = self.extra_volume(request)?;
        Ok((host, outcome.status()))
    }
}
