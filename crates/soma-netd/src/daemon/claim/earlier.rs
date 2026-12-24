//! A claim asked again whose first bundle can no longer be given to it.
//!
//! Either a previous process assigned that bundle, and its TAP and its challenge went with the
//! process, or this one could not deliver it and its release was not complete. The peer never
//! learned of it, or it would not ask, so the claim can only be answered with another one. The
//! first is given back before that, so one operation never holds two.

use crate::{
    AssignmentRecord, ConntrackZone, Error, InstanceId, OperationId, PeerIdentity, ReleaseEvidence,
};

use super::{ClaimRequest, State, replays};
use crate::daemon::{
    Slot,
    custody::IN_FLIGHT,
    teardown::{HOLD_PATIENCE, tear_down_recorded},
};

impl State {
    /// Settles a claim refused after its bundle was built, from what the bundle's release left.
    ///
    /// One whose release is not complete is kept for that claim asked again, which gives it back
    /// before it takes another. No peer was given it, so it was never activated.
    pub(super) fn refuse(
        &self,
        operation: (InstanceId, OperationId),
        slot: Slot,
        (lease_index, zone): (u32, ConntrackZone),
        evidence: &ReleaseEvidence,
    ) {
        if evidence.recyclable {
            self.broker.recycle(lease_index, zone);
        }
        if !evidence.complete {
            eprintln!("soma-netd: release of a refused claim incomplete: {evidence:?}");
            self.maps().refused.insert(operation, slot);
        }
        self.abandon(operation);
    }
}

/// Gives back the bundle this exact claim was assigned before, if it still holds one.
///
/// The record names what the lost assignment did, so the claim is asked the questions a replay is.
///
/// # Errors
///
/// Returns [`Error::Unauthorized`] or [`Error::ReplayMismatch`] for a claim that is not the
/// record's own, [`Error::InvalidState`] for a bundle that was activated, because a machine may run
/// on it, and a failure to read that or to verify the bundle gone.
pub(super) fn settle_earlier(
    state: &State,
    peer: PeerIdentity,
    (instance, operation, vsock_cid, intent): ClaimRequest<'_>,
) -> Result<(), Error> {
    let identity = (instance, operation);
    let refused = state.maps().refused.get(&identity).copied();
    let Some(slot) =
        refused.map_or_else(|| state.broker.assigned_before(identity), |s| Ok(Some(s)))?
    else {
        return Ok(());
    };
    let Some(record) = unreleased(state, slot)? else {
        state.maps().refused.remove(&identity);
        return Ok(());
    };
    replays(&record, record.owner, peer, (vsock_cid, intent))?;
    state.hold(slot, peer.uid(), HOLD_PATIENCE)?;
    let given_back = give_back(state, slot, refused.is_some());
    state.settle(slot);
    if given_back.is_ok() {
        state.maps().refused.remove(&identity);
    }
    given_back
}

fn unreleased(state: &State, slot: Slot) -> Result<Option<AssignmentRecord>, Error> {
    match state.broker.ledger().lookup(slot.0, slot.1) {
        Ok(entry) => Ok((!entry.released).then_some(entry.record)),
        Err(Error::NotAssigned) => Ok(None),
        Err(error) => Err(error),
    }
}

/// Tears down a bundle that was never activated, while its slot is held.
///
/// The kernel is asked that of a bundle of a previous process. One this process `refused` was given
/// to nobody, and its half-done release may have taken the namespace that would answer.
fn give_back(state: &State, slot: Slot, refused: bool) -> Result<(), Error> {
    // A release may have ended before the slot was held.
    let Some(record) = unreleased(state, slot)? else {
        return Ok(());
    };
    if !refused {
        match state.broker.recovered(&record) {
            Ok(_) => return Err(Error::InvalidState("the earlier bundle was activated")),
            Err(Error::InvalidState(_)) => {}
            Err(error) => return Err(error),
        }
    }
    let turn = state.teardowns.acquire().ok_or(IN_FLIGHT)?;
    if tear_down_recorded(state, &record, &turn) {
        Ok(())
    } else {
        Err(Error::InvalidState("the earlier bundle is not gone"))
    }
}
