//! Who may work on one bundle slot at a time.
//!
//! Activation, an egress change and release each take the assignment out of the live map and
//! do their kernel work outside the lock. While one of them holds it the slot is busy, and a
//! release waits for that instead of concluding that only the ledger names the bundle, tearing
//! it down underneath the other request and recycling its lease a second time. An egress change
//! waits as well, so a deny is never told that a bundle being opened is not assigned.
//!
//! A claim keeps the slot of its new bundle busy from before the peer learns the bundle's name until
//! the assignment is in the live map or was taken back.
//!
//! Background work on a bundle a previous process assigned takes the slot the same way, but
//! never waits for it: a slot a request is working on is left for a later pass.

use std::time::{Duration, Instant};

use crate::{Assigned, AssignmentRecord, Error, InstanceId, OperationId};

use super::{Owned, Slot, State};

/// The refusal of a request that found another one working on its slot for its whole patience.
pub(super) const IN_FLIGHT: Error = Error::InvalidState("assignment in flight");

/// The Instance and Launch operation one assignment holds.
pub(super) fn operation_of(assigned: &Assigned) -> (InstanceId, OperationId) {
    let record = assigned.record();
    (record.instance, record.operation)
}

/// What became of an attempt to take the slot of a bundle for background work.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Earlier {
    /// The slot is taken and busy until [`State::settle`].
    Held,
    /// A request is working on the slot, or is claiming under the record's identity.
    Busy,
    /// This process assigned the bundle or gave it the egress it has; it is not to be put back.
    Ours,
}

/// One release being served, until it is dropped.
pub(super) struct Releasing<'a> {
    state: &'a State,
    asked: (Slot, u32),
}

impl Drop for Releasing<'_> {
    fn drop(&mut self) {
        self.state.maps().releasing.remove(&self.asked);
    }
}

impl State {
    /// Marks a release of `slot` by `peer` as being served, or answers `None` when one already is.
    ///
    /// The peer is part of the mark, because a release another peer asked for may yet be refused
    /// and so stands in for nobody else's.
    pub(super) fn releasing(&self, slot: Slot, peer: u32) -> Option<Releasing<'_>> {
        let asked = (slot, peer);
        // Only the request that made the mark is given the guard that ends it.
        let marked = self.maps().releasing.insert(asked);
        marked.then(|| Releasing { state: self, asked })
    }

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

    /// Takes a slot for a release or an egress change by `peer` once no other request is working
    /// on it, whether or not this process holds its assignment.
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
                return Err(IN_FLIGHT);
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

    /// Takes the slot of `record` for background work, if a previous process assigned it and
    /// no request is working on it now. It never waits.
    ///
    /// A claim still being built has no slot yet, so it is known by its identity alone. Such a
    /// record is answered busy, not ours: once the claim is owned its slot is known, and a
    /// previous process's record under the same identity is then told apart from it.
    pub(super) fn hold_earlier(&self, record: &AssignmentRecord) -> Earlier {
        let slot = (record.bundle, record.generation);
        let identity = (record.instance, record.operation);
        let mut maps = self.maps();
        if maps.assigned.contains_key(&slot)
            || maps.earlier.contains_key(&slot)
            || maps.operations.get(&identity) == Some(&slot)
        {
            Earlier::Ours
        } else if maps.pending.contains(&identity) || !maps.busy.insert(slot) {
            Earlier::Busy
        } else {
            Earlier::Held
        }
    }

    /// Whether this process opened the egress a bundle has now, whoever assigned the bundle.
    pub(super) fn window_open(&self, slot: Slot) -> bool {
        let maps = self.maps();
        let held = maps.assigned.get(&slot);
        held.map(|owned| &owned.assigned.current)
            .or_else(|| maps.earlier.get(&slot))
            .is_some_and(|current| current.egress().forwards())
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
