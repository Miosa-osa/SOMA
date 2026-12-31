//! One bounded filesystem request and the guest's single answer to it.

use std::time::Instant;

use crate::{FileOutcome, FileRequest, GuestMessage, HostMessage, OperationId};

use super::super::{
    channel::channel_failure,
    deadline,
    error::{ControlError, ControlFailureClass, ControlStage},
};
use super::{HostControlIo, RepairedHostControl, fresh_operation, message_operation};

impl<I: HostControlIo> RepairedHostControl<I> {
    /// Issues one filesystem request and returns the guest's answer with the reusable owner.
    ///
    /// The operation identity is minted rather than taken from the caller, for the reason
    /// the host-control operation policy gives.
    ///
    /// # Errors
    ///
    /// Returns a redacted File error after poisoning the transport exactly once.
    pub fn file(self, request: FileRequest) -> Result<(Self, FileOutcome), ControlError> {
        let deadline = deadline::file_request(&request);
        self.file_until(request, deadline)
    }

    /// Issues one filesystem request that must be answered by `deadline`.
    pub(super) fn file_until(
        mut self,
        request: FileRequest,
        deadline: Instant,
    ) -> Result<(Self, FileOutcome), ControlError> {
        let operation = self.send_file_request(request, deadline)?;
        let outcome = self.receive_file_outcome(operation, deadline)?;
        Ok((self, outcome))
    }

    /// Reserves a fresh operation id and sends one filesystem request on the authenticated channel.
    pub(super) fn send_file_request(
        &mut self,
        request: FileRequest,
        deadline: Instant,
    ) -> Result<OperationId, ControlError> {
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
        if let Err(failure) = self
            .channel
            .send_host(&HostMessage::file(operation, request), deadline)
        {
            return Err(channel_failure(
                &mut self.channel,
                ControlStage::File,
                failure,
            ));
        }
        Ok(operation)
    }

    /// Receives and validates the guest's single filesystem outcome for `operation`.
    pub(super) fn receive_file_outcome(
        &mut self,
        operation: OperationId,
        deadline: Instant,
    ) -> Result<FileOutcome, ControlError> {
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
            GuestMessage::FileOutcome { outcome, .. } => Ok(outcome),
            GuestMessage::Stdout { .. }
            | GuestMessage::Stderr { .. }
            | GuestMessage::Terminal { .. }
            | GuestMessage::RepairComplete { .. }
            | GuestMessage::SuspendAck { .. }
            | GuestMessage::ShutdownAck { .. }
            | GuestMessage::WorkspaceOutcome { .. }
            | GuestMessage::HoldOutcome { .. }
            | GuestMessage::ExtraVolumeOutcome { .. }
            | GuestMessage::BulkCipherAck { .. }
            | GuestMessage::PtyOutcome { .. } => Err(self
                .channel
                .fail(ControlStage::File, ControlFailureClass::Lifecycle)),
        }
    }
}
