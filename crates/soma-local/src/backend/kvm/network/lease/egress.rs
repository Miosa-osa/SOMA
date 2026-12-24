//! Changing the egress of the Instance a lease belongs to.

use std::{path::Path, time::Duration};

use soma_netd::{BrokerClient, ClientError, EGRESS_ANSWER_CEILING, EgressClass, Reply, Request};

use crate::{
    EgressSetFailure, EgressSetOutcome, EgressSetRequest, backend::kvm::host::CONTROL_CEILING,
};

use super::{ACTIVATION_PATIENCE, Activation, Lease};

/// How long the broker is given for each step of one egress change.
///
/// The change is made in the host's turn at the rules, so while it is waited for no deny can be
/// asked for. It is longer than the longest the broker takes over one change, so a close that was
/// made is never read as one that was not, and short enough that a deny behind a change the broker
/// is slow to answer is answered before the caller of that deny stops waiting.
const PATIENCE: Duration = EGRESS_ANSWER_CEILING.saturating_add(Duration::from_secs(2));

const _: () = assert!(
    PATIENCE.as_secs() > EGRESS_ANSWER_CEILING.as_secs(),
    "a change the broker made must not be read as one it did not confirm"
);
const _: () = assert!(
    ACTIVATION_PATIENCE.as_secs() + 2 * PATIENCE.as_secs() < CONTROL_CEILING.as_secs(),
    "a deny behind a slow change must be answered before its caller stops waiting"
);

impl Lease {
    /// Opens or closes this Instance's egress through the broker and reports what is in force.
    ///
    /// The broker answers only once the rules are in the kernel, and a close has flushed the
    /// tracked flows by then, so an outcome is a statement about the network, not a promise.
    pub(in crate::backend::kvm) fn set_egress(
        &self,
        wanted: EgressSetRequest,
    ) -> Result<EgressSetOutcome, EgressSetFailure> {
        // The rules of a bundle that is not activated cannot be changed, and an activation that
        // is still in flight is waited for, as a dial waits for it.
        if matches!(
            self.settled.wait(ACTIVATION_PATIENCE),
            Activation::Running | Activation::Refused
        ) {
            return Err(EgressSetFailure::NotActive);
        }
        let request = Request::SetEgress {
            instance: self.instance,
            bundle: self.bundle,
            generation: self.generation,
            egress: if wanted.open {
                EgressClass::PublicInternet
            } else {
                EgressClass::Denied
            },
            dns: wanted.dns,
        };
        ask(&self.socket, &request)
    }

    /// Builds what denies this Instance's egress from a thread that does not hold the lease.
    ///
    /// The thread that holds the lease also runs the guest's commands, one at a time, so a deny
    /// that had to wait for it would wait for the command. This asks the broker over a connection
    /// of its own each time, as an activation off the launch path does, and names the same
    /// bundle and generation, so it can deny nothing but this lease's egress and denies nothing
    /// once the bundle is released.
    pub(in crate::backend::kvm) fn denier(&self) -> crate::backend::kvm::egress::Deny {
        let (socket, settled) = (self.socket.clone(), std::sync::Arc::clone(&self.settled));
        let request = Request::SetEgress {
            instance: self.instance,
            bundle: self.bundle,
            generation: self.generation,
            egress: EgressClass::Denied,
            dns: false,
        };
        Box::new(move || {
            // The rules of a bundle that was never activated were never opened.
            if matches!(
                settled.wait(ACTIVATION_PATIENCE),
                Activation::Running | Activation::Refused
            ) {
                return Err(EgressSetFailure::NotActive);
            }
            ask(&socket, &request)
        })
    }
}

/// Asks the broker for one egress change over a connection of its own, once.
///
/// The lease's own connection is idle for as long as the machine runs, so the broker has closed
/// it by the time a window is opened. A change the broker did not answer in time is not asked
/// for again here: the watch owes a deny for it, and the broker does not apply an open it had
/// not begun when this connection closed.
fn ask(socket: &Path, request: &Request) -> Result<EgressSetOutcome, EgressSetFailure> {
    let connection = BrokerClient::connect_within(socket, PATIENCE)
        .map_err(|_| EgressSetFailure::Unavailable)?;
    answered(&connection.call(request))
}

/// Reads the broker's answer to an egress change.
fn answered(
    answer: &Result<(Reply, Option<std::os::fd::OwnedFd>), ClientError>,
) -> Result<EgressSetOutcome, EgressSetFailure> {
    match answer {
        &Ok((
            Reply::EgressSet {
                open, dns, changed, ..
            },
            None,
        )) => Ok(EgressSetOutcome { open, dns, changed }),
        &Err(ClientError::Refused(code)) => Err(refusal(code)),
        // A reply that is not the egress answer, or no answer at all.
        Ok(_) | Err(_) => Err(EgressSetFailure::Unavailable),
    }
}

/// What a broker refusal of an egress change means to the caller: 11 and 16 are a bundle that is
/// not (or no longer) activated, 18 is an authorization refusal, and everything else is a kernel
/// or tool failure while applying the rules.
const fn refusal(code: u16) -> EgressSetFailure {
    match code {
        11 | 16 => EgressSetFailure::NotActive,
        18 => EgressSetFailure::Unavailable,
        _ => EgressSetFailure::FlipFailed,
    }
}
