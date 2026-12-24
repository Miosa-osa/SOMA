//! Dialing one guest port on behalf of the peer that owns the assignment.
//!
//! Every check that makes this safe is a property of the assignment the broker already holds,
//! not of anything the request says: the owner is the authenticated peer that claimed the
//! bundle, the Instance must be the one the ledger bound to it, the destination is that
//! bundle's own guest, and the port must be on the broker's allowlist.
//! A bundle a previous process assigned is held by its unreleased ledger record alone, and the
//! same checks are made against that.

use std::os::fd::{AsFd, OwnedFd};

use crate::{
    AssignmentRecord, BundleId, CleanupGeneration, Error, InstanceId, PeerIdentity, Reply,
    TransferHeader, error_code, send_tap,
};

use super::{Slot, State};

pub(super) fn connect(
    state: &State,
    connection: &OwnedFd,
    peer: PeerIdentity,
    target: (InstanceId, BundleId, CleanupGeneration, u16),
) -> Reply {
    let (instance, bundle, generation, port) = target;
    let slot = (bundle, generation);
    // Looked up and checked under the lock; the dial itself, which can wait for the guest,
    // runs after it is released so a slow guest never delays a claim.
    let live = state.maps().assigned.get(&slot).map(|owned| {
        let record = owned.assigned.record();
        authorize(owned.peer, peer.uid(), record.instance, instance)?;
        let plan = state.broker.connect_plan(&owned.assigned, port)?;
        Ok((plan, record.intent_digest))
    });
    // The ledger is read, and a namespace entered, with no lock held.
    let planned = live.unwrap_or_else(|| {
        let record = recorded(state, slot, peer, instance)?;
        let bundle = state.broker.recovered(&record)?;
        let plan = state.broker.recovered_plan(&bundle, port)?;
        Ok((plan, record.intent_digest))
    });
    let (plan, intent) = match planned {
        Ok(planned) => planned,
        Err(error) => return Reply::Failed(error_code(&error)),
    };
    let header = TransferHeader {
        bundle,
        generation,
        intent,
    };
    let socket = match plan.dial() {
        Ok(socket) => socket,
        Err(error) => return Reply::Failed(error_code(&error)),
    };
    match send_tap(connection.as_fd(), &header, socket.as_fd()) {
        Ok(()) => Reply::Connected { bundle, generation },
        Err(error) => Reply::Failed(error_code(&error)),
    }
}

/// The unreleased ledger record of a bundle this process holds no assignment for, if `peer`
/// claimed it for `instance`.
///
/// Every live bundle is such a one after a broker restart. The record names the owner as the
/// lost assignment did, so it is asked the same questions, and a released one is refused as a
/// bundle nobody holds.
pub(super) fn recorded(
    state: &State,
    slot: Slot,
    peer: PeerIdentity,
    instance: InstanceId,
) -> Result<AssignmentRecord, Error> {
    let entry = state.broker.ledger().lookup(slot.0, slot.1)?;
    if entry.released {
        return Err(Error::NotAssigned);
    }
    authorize(
        entry.record.owner,
        peer.uid(),
        entry.record.instance,
        instance,
    )?;
    Ok(entry.record)
}

/// Whether this peer may dial the guest of an assignment claimed by `owner` for `bound`.
///
/// The peer is the kernel-derived identity of the connection and the Instance is what the
/// request names; both must agree with the assignment the broker holds.
pub(super) fn authorize(
    owner: u32,
    peer: u32,
    bound: InstanceId,
    asked: InstanceId,
) -> Result<(), Error> {
    if owner != peer {
        return Err(Error::Unauthorized("assignment owner"));
    }
    if bound != asked {
        return Err(Error::Unauthorized("assignment instance"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn instance(byte: u8) -> InstanceId {
        InstanceId::new([byte; 16]).expect("id")
    }

    #[test]
    fn only_the_claiming_peer_and_the_bound_instance_may_dial() {
        assert_eq!(authorize(7, 7, instance(1), instance(1)), Ok(()));
        assert_eq!(
            authorize(7, 8, instance(1), instance(1)),
            Err(Error::Unauthorized("assignment owner"))
        );
        assert_eq!(
            authorize(7, 7, instance(1), instance(2)),
            Err(Error::Unauthorized("assignment instance"))
        );
        // A wrong peer is reported as such even when the instance is also wrong, so the reply
        // never confirms which instance a bundle belongs to.
        assert_eq!(
            authorize(7, 8, instance(1), instance(2)),
            Err(Error::Unauthorized("assignment owner"))
        );
    }
}
