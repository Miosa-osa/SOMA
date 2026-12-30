//! Holding the workload still for a capture, against a guest that may be slow to answer.
//!
//! A capture must not wait long for its guest, and a guest that is only slow must not lose its
//! session to one. So each request here is sent in one step and its answer read in another, and
//! the host may do its own work between the two: [`RepairedHostControl::answers_within`] says
//! whether the answer has begun to arrive, and takes nothing. What is [`Owed`] has to be read
//! before the session carries another request.

use std::time::Duration;

use crate::{GuestMessage, HoldOutcome, HoldRequest, HostMessage, OperationId};

use super::super::{
    channel::channel_failure,
    deadline,
    error::{ControlError, ControlFailureClass, ControlStage},
};
use super::{GuestApi, HostControlIo, RepairedHostControl, message_operation, ranged::probe};

/// A request whose one answer has not been read.
#[must_use = "the session carries no other request until the answer is read"]
pub struct Owed {
    operation: OperationId,
    /// What a level probe expects to be echoed; a hold has none.
    nonce: Option<Vec<u8>>,
}

/// The answer to an [`Owed`] request.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OwedAnswer {
    /// The guest API level, as [`RepairedHostControl::probe_guest_api`] would have answered it.
    Api(GuestApi),
    /// What became of the hold or the release.
    Hold(HoldOutcome),
}

impl<I: HostControlIo> RepairedHostControl<I> {
    /// Asks which API level the guest speaks, without waiting for the answer.
    ///
    /// # Errors
    ///
    /// Returns a redacted error after poisoning the transport exactly once.
    pub fn ask_guest_api(mut self, nonce: &[u8]) -> Result<(Self, Owed), ControlError> {
        let Some(request) = probe::request(nonce) else {
            return Err(self.hold_failure(ControlFailureClass::Lifecycle));
        };
        let operation = self.send_file_request(request, deadline::file())?;
        let nonce = Some(nonce.to_vec());
        Ok((self, Owed { operation, nonce }))
    }

    /// Asks the guest to hold its workload or to release it, without waiting for the answer.
    ///
    /// The session must have learned that the guest [`GuestApi::has_program_hold`]: an older one
    /// would end the session on the request, so sending it unasked fails here instead.
    ///
    /// # Errors
    ///
    /// Returns a redacted error after poisoning the transport exactly once.
    pub fn ask_hold(mut self, request: HoldRequest) -> Result<(Self, Owed), ControlError> {
        if !self.api.is_some_and(GuestApi::has_program_hold) {
            return Err(self.hold_failure(ControlFailureClass::Lifecycle));
        }
        let Some(operation) = super::fresh_operation() else {
            return Err(self.hold_failure(ControlFailureClass::Io));
        };
        if !self.operations.reserve(operation) {
            return Err(self.hold_failure(ControlFailureClass::Lifecycle));
        }
        let message = HostMessage::Hold { operation, request };
        if let Err(failure) = self.channel.send_host(&message, deadline::file()) {
            let stage = ControlStage::Hold;
            return Err(channel_failure(&mut self.channel, stage, failure));
        }
        let nonce = None;
        Ok((self, Owed { operation, nonce }))
    }

    /// Whether the guest begins to answer within `budget`; the answer itself stays unread.
    ///
    /// # Errors
    ///
    /// Returns a redacted error after poisoning the transport exactly once, when it is over.
    pub fn answers_within(mut self, budget: Duration) -> Result<(Self, bool), ControlError> {
        match self.channel.io.await_input(deadline::after(budget)) {
            Ok(begun) => Ok((self, begun)),
            Err(()) => Err(self.hold_failure(ControlFailureClass::Io)),
        }
    }

    /// Reads the answer to `owed`, which must arrive whole within `budget`.
    ///
    /// # Errors
    ///
    /// Returns a redacted error after poisoning the transport exactly once.
    pub fn owed_answer(
        mut self,
        owed: Owed,
        budget: Duration,
    ) -> Result<(Self, OwedAnswer), ControlError> {
        let Owed { operation, nonce } = owed;
        let deadline = deadline::after(budget);
        if let Some(nonce) = nonce {
            let outcome = self.receive_file_outcome(operation, deadline)?;
            let level = probe::level(&outcome, &nonce);
            self.api = Some(level);
            return Ok((self, OwedAnswer::Api(level)));
        }
        let answer = match self.channel.receive_guest(deadline) {
            Ok(answer) => answer,
            Err(failure) => {
                let stage = ControlStage::Hold;
                return Err(channel_failure(&mut self.channel, stage, failure));
            }
        };
        if message_operation(&answer) != operation {
            return Err(self.hold_failure(ControlFailureClass::Protocol));
        }
        match answer {
            GuestMessage::HoldOutcome { outcome, .. } => Ok((self, OwedAnswer::Hold(outcome))),
            _ => Err(self.hold_failure(ControlFailureClass::Lifecycle)),
        }
    }

    fn hold_failure(&mut self, class: ControlFailureClass) -> ControlError {
        self.channel.fail(ControlStage::Hold, class)
    }
}
