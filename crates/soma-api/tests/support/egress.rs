//! What the route double holds for the network routes: one sandbox's broker bundle.

use std::{collections::VecDeque, sync::Arc};

use soma::InstanceId;
use soma_local::{EgressSetFailure, EgressSetOutcome, EgressSetRequest};

/// Whether the host's backend can hold an egress window.
#[derive(Default, PartialEq, Eq)]
pub enum Windows {
    /// As the KVM backend with hosted machines: a sandbox may hold one.
    #[default]
    Possible,
    /// As any other backend: no sandbox holds one, and none can confirm a deny.
    Never,
}

/// A host shared by every facade of a pool: what it answers a change of one sandbox's egress.
pub type Host = dyn Fn(&InstanceId, EgressSetRequest) -> Result<EgressSetOutcome, EgressSetFailure>
    + Send
    + Sync;

/// The egress of the sandbox the double serves, as a host that holds its bundle answers.
#[derive(Default)]
pub struct EgressFake {
    /// Whether a sandbox of this host can hold a window at all.
    pub windows: Windows,
    /// Whether the last launch asked for a network whose egress can be opened later.
    pub windowed: bool,
    /// Whether the rules now permit egress.
    pub open: bool,
    /// What the next changes answer instead of applying, in order.
    pub failures: VecDeque<EgressSetFailure>,
    /// Every change the routes asked the host for, in order.
    pub requests: Vec<EgressSetRequest>,
    /// A host that answers every change without applying it, as one whose rules did not move.
    pub stuck: bool,
    /// What happens elsewhere in the service while the host works on the next change.
    pub meanwhile: Option<Box<dyn FnOnce() + Send>>,
    /// A host of several sandboxes that answers every change itself, whichever facade asks.
    pub host: Option<Arc<Host>>,
    /// Which facade of its pool this is, where a test numbers them to tell them apart.
    pub facade: usize,
}

impl EgressFake {
    pub fn set(
        &mut self,
        instance_id: &InstanceId,
        request: EgressSetRequest,
    ) -> Result<EgressSetOutcome, EgressSetFailure> {
        self.requests.push(request);
        if let Some(host) = &self.host {
            return host(instance_id, request);
        }
        if let Some(meanwhile) = self.meanwhile.take() {
            meanwhile();
        }
        if let Some(failure) = self.failures.pop_front() {
            return Err(failure);
        }
        if !self.windowed {
            return Err(EgressSetFailure::NotWindowed);
        }
        if self.stuck {
            return Ok(EgressSetOutcome {
                open: self.open,
                dns: self.open,
                changed: false,
            });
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
