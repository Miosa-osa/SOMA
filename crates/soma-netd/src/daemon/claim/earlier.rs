//! A claim asked again of a broker that restarted after it had assigned it a bundle.
//!
//! The peer never learned of that bundle, or it would not ask, and its TAP and its challenge went
//! with the process that held them, so the claim can only be answered with another one. The first
//! is given back before that, so one operation never holds two.

use crate::{AssignmentRecord, Error, PeerIdentity};

use super::{ClaimRequest, State, replays};
use crate::daemon::{
    Slot,
    custody::IN_FLIGHT,
    teardown::{HOLD_PATIENCE, tear_down_recorded},
};

/// Gives back the bundle a previous process assigned to this exact claim, if there is one.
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
    let Some(slot) = state.broker.assigned_before((instance, operation))? else {
        return Ok(());
    };
    let Some(record) = unreleased(state, slot)? else {
        return Ok(());
    };
    replays(&record, record.owner, peer, (vsock_cid, intent))?;
    state.hold(slot, peer.uid(), HOLD_PATIENCE)?;
    let given_back = give_back(state, slot);
    state.settle(slot);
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
fn give_back(state: &State, slot: Slot) -> Result<(), Error> {
    // A release may have ended before the slot was held.
    let Some(record) = unreleased(state, slot)? else {
        return Ok(());
    };
    match state.broker.recovered(&record) {
        Ok(_) => return Err(Error::InvalidState("the earlier bundle was activated")),
        Err(Error::InvalidState(_)) => {}
        Err(error) => return Err(error),
    }
    let turn = state.teardowns.acquire().ok_or(IN_FLIGHT)?;
    if tear_down_recorded(state, &record, &turn) {
        Ok(())
    } else {
        Err(Error::InvalidState("the earlier bundle is not gone"))
    }
}
