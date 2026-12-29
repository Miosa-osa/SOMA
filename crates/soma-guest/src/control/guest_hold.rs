//! The outcome of one authenticated hold request.

use std::time::Instant;

use crate::{GuestMessage, HoldOutcome};

use super::{
    channel::channel_failure,
    error::{ControlError, ControlFailureClass, ControlStage},
    guest::GuestControl,
    guest_state::{GuestState, active_stage},
    io::ControlIo,
};

impl<I: ControlIo> GuestControl<I> {
    /// Sends the one outcome that answers the pending hold request and returns to idle.
    ///
    /// # Errors
    ///
    /// Returns a redacted Hold error after poisoning an illegal or failed outcome.
    pub fn hold_outcome(
        self,
        outcome: HoldOutcome,
        deadline: Instant,
    ) -> Result<Self, ControlError> {
        let Self {
            mut channel,
            state,
            operations,
        } = self;
        let operation = match state {
            GuestState::HoldPending(operation) => operation,
            other => return Err(channel.fail(active_stage(&other), ControlFailureClass::Lifecycle)),
        };
        if let Err(failure) =
            channel.send_guest(&GuestMessage::HoldOutcome { operation, outcome }, deadline)
        {
            return Err(channel_failure(&mut channel, ControlStage::Hold, failure));
        }
        Ok(Self {
            channel,
            state: GuestState::RepairedIdle,
            operations,
        })
    }
}
