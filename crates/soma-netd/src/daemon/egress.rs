//! Changing the egress of an activated assignment on behalf of the peer that owns it.
//!
//! The checks are the assignment's own, the same ones a guest dial makes: the owner is the
//! authenticated peer that claimed the bundle and the Instance must be the one the ledger bound
//! to it. The assignment is taken out of the map for the change, as activation does, and a
//! change that finds another request working on the bundle waits for it, as a release does.
//!
//! A client stops waiting after a while and then asks for a deny on another connection. That
//! deny must have the last word, so two things hold whatever order the two requests are served
//! in: the deny waits for an open that is being applied and is never told the bundle is not
//! assigned, and an open that takes the bundle after its peer has gone is not applied.

use std::{
    os::fd::{AsRawFd as _, OwnedFd},
    time::Duration,
};

use crate::{Error, PeerIdentity, Reply, Request, error_code};

use super::{State, connect::authorize, teardown::HOLD_PATIENCE};

/// The longest the broker takes to answer one egress change it has begun to serve: the wait for
/// another request working on the bundle, and then the change.
///
/// It leaves out the wait for the lifecycle gate, which a `Reconcile` request holds alone for as
/// long as it runs. Nothing in this repository but the broker's tests sends one, so a deployment
/// whose operator does can see a change answered later than this.
///
/// A client that waits less gives up on changes that were made.
pub const EGRESS_ANSWER_CEILING: Duration =
    HOLD_PATIENCE.saturating_add(crate::bundle::CHANGE_CEILING);

pub(super) fn set_egress(
    state: &State,
    connection: &OwnedFd,
    peer: PeerIdentity,
    change: &Request,
) -> Reply {
    let &Request::SetEgress {
        instance,
        bundle,
        generation,
        egress,
        dns,
    } = change
    else {
        return Reply::Failed(error_code(&Error::Protocol("not an egress change")));
    };
    let _busy = state.traffic.enter();
    let slot = (bundle, generation);
    let mut owned = match state.hold(slot, peer.uid(), HOLD_PATIENCE) {
        Ok(Some(owned)) => owned,
        Ok(None) => {
            state.settle(slot);
            return Reply::Failed(error_code(&Error::NotAssigned));
        }
        // Still being worked on. The code of an invalid state says that the bundle is not
        // active, which a caller may read as closed, and this one may be open.
        Err(Error::InvalidState(what)) => {
            return Reply::Failed(error_code(&Error::Protocol(what)));
        }
        Err(error) => return Reply::Failed(error_code(&error)),
    };
    let result = authorize(
        owned.peer,
        peer.uid(),
        owned.assigned.record().instance,
        instance,
    )
    .and_then(|()| {
        if egress.forwards() && hung_up(connection) {
            return Err(Error::Protocol("the peer that asked to open is gone"));
        }
        state.broker.set_egress(&mut owned.assigned, egress, dns)
    });
    state.own(owned);
    match result {
        Ok(change) => Reply::EgressSet {
            bundle,
            generation,
            open: change.egress.forwards(),
            dns: change.dns,
            changed: change.changed,
        },
        Err(error) => Reply::Failed(error_code(&error)),
    }
}

/// Whether the peer closed or shut down its end, or this process could not find out.
fn hung_up(connection: &OwnedFd) -> bool {
    let mut poll = libc::pollfd {
        fd: connection.as_raw_fd(),
        events: libc::POLLRDHUP,
        revents: 0,
    };
    // SAFETY: `poll` receives one valid `pollfd` and its count, and does not wait.
    unsafe { libc::poll(&raw mut poll, 1, 0) != 0 }
}
