//! What the route double holds for the network routes: one sandbox's broker bundle.

use std::collections::VecDeque;

use soma_local::{EgressSetFailure, EgressSetOutcome, EgressSetRequest};

/// The egress of the sandbox the double serves, as a host that holds its bundle answers.
#[derive(Default)]
pub struct EgressFake {
    /// Whether the last launch asked for a network whose egress can be opened later.
    pub windowed: bool,
    /// Whether the rules now permit egress.
    pub open: bool,
    /// What the next changes answer instead of applying, in order.
    pub failures: VecDeque<EgressSetFailure>,
    /// Every change the routes asked the host for, in order.
    pub requests: Vec<EgressSetRequest>,
    /// What happens elsewhere in the service while the host works on the next change.
    pub meanwhile: Option<Box<dyn FnOnce() + Send>>,
}

impl EgressFake {
    pub fn set(&mut self, request: EgressSetRequest) -> Result<EgressSetOutcome, EgressSetFailure> {
        self.requests.push(request);
        if let Some(meanwhile) = self.meanwhile.take() {
            meanwhile();
        }
        if let Some(failure) = self.failures.pop_front() {
            return Err(failure);
        }
        if !self.windowed {
            return Err(EgressSetFailure::NotWindowed);
        }
        let changed = self.open != request.open;
        self.open = request.open;
        Ok(EgressSetOutcome {
            open: request.open,
            dns: request.open && request.dns,
            changed,
        })
    }
}
