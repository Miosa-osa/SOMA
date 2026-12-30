//! The outcome of one authenticated extra data-volume request.

use std::time::Instant;

use crate::{ExtraVolumeOutcome, GuestMessage};

use super::{
    channel::channel_failure,
    error::{ControlError, ControlFailureClass, ControlStage},
    guest::GuestControl,
    guest_state::{GuestState, active_stage},
    io::ControlIo,
};

impl<I: ControlIo> GuestControl<I> {
    /// Sends the one outcome that answers the pending extra data-volume request and returns to
    /// idle.
    ///
    /// # Errors
    ///
    /// Returns a redacted `ExtraVolume` error after poisoning an illegal or failed outcome.
    pub fn extra_volume_outcome(
        self,
        outcome: ExtraVolumeOutcome,
        deadline: Instant,
    ) -> Result<Self, ControlError> {
        let Self {
            mut channel,
            state,
            operations,
        } = self;
        let operation = match state {
            GuestState::ExtraVolumePending(operation) => operation,
            other => return Err(channel.fail(active_stage(&other), ControlFailureClass::Lifecycle)),
        };
        if let Err(failure) = channel.send_guest(
            &GuestMessage::ExtraVolumeOutcome { operation, outcome },
            deadline,
        ) {
            return Err(channel_failure(
                &mut channel,
                ControlStage::ExtraVolume,
                failure,
            ));
        }
        Ok(Self {
            channel,
            state: GuestState::RepairedIdle,
            operations,
        })
    }
}
