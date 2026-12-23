//! Who may work on one bundle slot at a time.
//!
//! Activation, an egress change and release each take the assignment out of the live map and
//! do their kernel work outside the lock. While one of them holds it the slot is busy, and a
//! release waits for that instead of concluding that only the ledger names the bundle, tearing
//! it down underneath the other request and recycling its lease a second time.

use std::time::{Duration, Instant};

use crate::Error;

use super::{Owned, Slot, State};

impl State {
    /// Takes the assignment out of the live map, keeping its operation identity reserved.
    ///
    /// The identity stays reserved until the kernel objects are actually gone, so a replayed
    /// claim can never be answered with a second lease while the first one still exists.
    /// The slot is busy until [`State::own`] or [`State::settle`], so a release that arrives
    /// meanwhile waits instead of treating the bundle as one only the ledger names.
    pub(super) fn disown(&self, slot: Slot) -> Option<Owned> {
        let mut maps = self.maps();
        let owned = maps.assigned.remove(&slot)?;
        maps.busy.insert(slot);
        Some(owned)
    }

    /// Takes a slot for release by `peer` once no other request is working on it, whether or
    /// not this process holds its assignment.
    ///
    /// Only one request at a time holds a slot, so two releases of one bundle, or a release
    /// and an activation, can never both tear it down and both recycle its lease.
    /// A peer that does not own the live assignment is refused under the same lock, before the
    /// slot is taken or marked busy, so a refused release never holds a slot and has no hold
    /// to end: it cannot clear the mark of the owner's request that takes the slot next.
    pub(super) fn hold(
        &self,
        slot: Slot,
        peer: u32,
        patience: Duration,
    ) -> Result<Option<Owned>, Error> {
        let deadline = Instant::now() + patience;
        let mut maps = self.maps();
        while maps.busy.contains(&slot) {
            let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                return Err(Error::InvalidState("assignment in flight"));
            };
            let waited = self.settled.wait_timeout(maps, left);
            maps = waited.unwrap_or_else(std::sync::PoisonError::into_inner).0;
        }
        if maps
            .assigned
            .get(&slot)
            .is_some_and(|owned| owned.peer != peer)
        {
            return Err(Error::Unauthorized("assignment owner"));
        }
        maps.busy.insert(slot);
        Ok(maps.assigned.remove(&slot))
    }

    /// Ends the work on a slot that was not given back with [`State::own`].
    ///
    /// Only the request that marked the slot busy may call this, and only while it still
    /// holds it: after `own` the slot may already be another request's.
    pub(super) fn settle(&self, slot: Slot) {
        self.maps().busy.remove(&slot);
        self.settled.notify_all();
    }
}
