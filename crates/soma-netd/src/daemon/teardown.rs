//! A release request: one verified teardown, answered only to the peer that claimed it.
//!
//! A release first waits a bounded moment for the request path to go quiet and then holds one
//! teardown permit, so a burst of releases neither stalls claims nor overruns the tool deadline.
//! It also waits for any other request working on the same bundle, so it never tears down an
//! assignment an activation or an egress change is holding.
//! A peer waits only so long for its answer, and one whose Launch failed asks once and keeps no
//! name to ask again with. So a release that outlasts the patience of one of those waits is
//! answered incomplete there and then, and goes on to tear the bundle down with nobody waiting.
//! Its connection ends with that answer, because this thread reads no further request from it; a
//! peer that asks again does so on a new one.
//! Asked again while the first is still being carried out, a release is answered incomplete at once
//! and leaves the work to the first, so repeats do not pile up behind a teardown that is stuck.
//! A bundle only the ledger still names, as every live Machine is after a broker restart, is
//! released from its durable record, and only to the peer that record names.
//! A record that is already released is answered from the record alone: its kernel objects were
//! verified gone when the release was written, so anything carrying those names now is not its.
//! That record is made durable before the answer, because the release that wrote it may have failed
//! to.
//! Only the release that writes the release record recycles the lease and the zone.
//! The host endpoints a start bound again for a bundle are given up by every release of it that
//! is answered complete, because the request that wrote the record may have been answered
//! incomplete when the record could not be made durable.
//! A bundle the ledger no longer names, because its released record was pruned or because it
//! never existed, has no owner to check and nothing to recycle; its release is answered as
//! complete only when a live inspection finds no pin and no kernel object under its name, which
//! is the condition pruning itself required, and is refused as not assigned otherwise.
//! Answered complete, it gives up the bundle's recovered host endpoints like any other release.

use std::{
    cell::Cell,
    os::fd::{AsFd, AsRawFd, OwnedFd},
    time::Duration,
};

use crate::{
    AssignmentRecord, BundleNames, Error, PeerIdentity, Reply, error_code, release,
    release::nothing_remains, release_record,
};

use super::{Owned, Slot, State, custody::IN_FLIGHT, deliver, operation_of, pacing::Permit};

/// The longest a release waits for the request path to go quiet before it runs anyway.
const RELEASE_PATIENCE: Duration = Duration::from_millis(500);
/// The longest an egress change waits for another request that is working on the same bundle, and
/// the longest a release does before it answers.
pub(super) const HOLD_PATIENCE: Duration = Duration::from_secs(10);
/// The longest a release waits for one of the teardown permits before it answers.
///
/// With the two waits above it leaves half of the minute a client gives an exchange for the
/// teardown itself when the permit comes in time.
pub(super) const TURN_PATIENCE: Duration = Duration::from_secs(19);

/// The peer of one release, which is answered once: with the outcome, or before it.
struct Asker<'a> {
    connection: &'a OwnedFd,
    answered: Cell<bool>,
}

impl Asker<'_> {
    /// Repeats `attempt`, which waits a bounded time, until it yields; the first one that does not
    /// answers the peer that its release is not complete, and ends the connection.
    fn outlast<T>(&self, mut attempt: impl FnMut() -> Option<T>) -> T {
        loop {
            if let Some(outcome) = attempt() {
                return outcome;
            }
            if !self.answered.get() {
                let unfinished = Reply::Released { complete: false };
                // A peer that cannot be answered now is given the outcome, and disconnected if it
                // cannot be given that either.
                if deliver(self.connection.as_fd(), &unfinished.encode()).is_ok() {
                    self.answered.set(true);
                    // The peer still reads the answer, and its next request fails at once instead
                    // of waiting here unread.
                    // SAFETY: `shutdown` takes no pointer argument, and the descriptor is open.
                    unsafe { libc::shutdown(self.connection.as_raw_fd(), libc::SHUT_RDWR) };
                }
            }
        }
    }

    /// Waits for a teardown permit, for as long as it takes.
    fn turn<'s>(&self, state: &'s State) -> Permit<'s> {
        self.outlast(|| state.teardowns.acquire())
    }
}

/// Serves one release to its end, and returns the reply unless the peer was answered before it.
pub(super) fn release_request(
    state: &State,
    connection: &OwnedFd,
    peer: PeerIdentity,
    slot: Slot,
) -> Option<Reply> {
    release_within(state, connection, peer, slot, HOLD_PATIENCE)
}

/// The same, answering once another request has held the bundle for `patience`.
pub(super) fn release_within(
    state: &State,
    connection: &OwnedFd,
    peer: PeerIdentity,
    slot: Slot,
    patience: Duration,
) -> Option<Reply> {
    let asker = Asker {
        connection,
        answered: Cell::new(false),
    };
    let Some(_serving) = state.releasing(slot, peer.uid()) else {
        return Some(Reply::Released { complete: false });
    };
    state.traffic.wait_quiet(RELEASE_PATIENCE);
    // A peer that does not own the live assignment is refused inside `hold` and holds nothing,
    // so the hold this ends is always this request's own.
    let result = asker
        .outlast(|| match state.hold(slot, peer.uid(), patience) {
            Err(error) if error == IN_FLIGHT => None,
            held => Some(held),
        })
        .and_then(|held| release_held(state, &asker, peer, slot, held));
    let reply = match result {
        Ok(complete) => Reply::Released { complete },
        Err(error) => {
            // A refused release leaves the machine's cleanup unproven, so its delete fails; the
            // reason has to be on the broker's log.
            eprintln!(
                "soma-netd: release of bundle {} refused: {error}",
                slot.0.short_hex()
            );
            Reply::Failed(error_code(&error))
        }
    };
    (!asker.answered.get()).then_some(reply)
}

/// Releases a slot this request holds, ends that hold, and answers whether the release is
/// verified complete.
fn release_held(
    state: &State,
    asker: &Asker<'_>,
    peer: PeerIdentity,
    slot: Slot,
    held: Option<Owned>,
) -> Result<bool, Error> {
    let Some(owned) = held else {
        let released = release_recorded(state, asker, peer, slot);
        state.settle(slot);
        return released;
    };
    let _turn = asker.turn(state);
    let operation = operation_of(&owned.assigned);
    let record = owned.assigned.record().clone();
    let evidence = release(&state.broker, owned.assigned);
    log_release(&record, &evidence);
    if evidence.complete {
        state.forget(operation);
    }
    if evidence.recyclable {
        state.recycle(&record);
    }
    state.settle(slot);
    Ok(evidence.complete)
}

/// Releases a bundle only the ledger names.
fn release_recorded(
    state: &State,
    asker: &Asker<'_>,
    peer: PeerIdentity,
    slot: Slot,
) -> Result<bool, Error> {
    let entry = match state.broker.ledger().lookup(slot.0, slot.1) {
        Ok(entry) => entry,
        Err(Error::NotAssigned) => return release_unrecorded(state, slot),
        Err(error) => return Err(error),
    };
    if entry.record.owner != peer.uid() {
        return Err(Error::Unauthorized("assignment owner"));
    }
    let operation = (entry.record.instance, entry.record.operation);
    if entry.released {
        // The marker may be one whose directory sync failed. Until it is durable a power loss
        // could bring the assignment back, so the release is not complete.
        if let Err(error) = state.broker.ledger().sync() {
            eprintln!("soma-netd: release incomplete: its record is not durable: {error}");
            return Ok(false);
        }
        // Nothing in the kernel is touched: names are the short form of the identity, and a
        // lease index or zone this record once held may belong to a newer bundle now.
        state.maps().earlier.remove(&slot);
        state.forget(operation);
        state.recovered().released(slot);
        return Ok(true);
    }
    Ok(tear_down_recorded(state, &entry.record, &asker.turn(state)))
}

/// Tears down the bundle of an unreleased `record` this process holds no assignment for, and
/// answers whether that is verified complete. The caller holds the bundle's slot.
pub(super) fn tear_down_recorded(
    state: &State,
    record: &AssignmentRecord,
    _turn: &Permit<'_>,
) -> bool {
    let slot = (record.bundle, record.generation);
    let evidence = release_record(&state.broker, record);
    log_release(record, &evidence);
    if evidence.complete {
        state.maps().earlier.remove(&slot);
        state.forget((record.instance, record.operation));
        // The translations are verified gone, so the endpoints a start bound again for them
        // have nothing left to stand for, whichever request wrote the release record.
        state.recovered().released(slot);
    }
    if evidence.recyclable {
        // This is the release that wrote the record, so it is the one that recycles.
        state.recycle(record);
    }
    evidence.complete
}

/// Answers a release of a bundle the ledger does not name.
///
/// A released record is pruned only once nothing in the kernel carries the bundle's name, so a
/// release replayed after that finds no record. The broker cannot tell that from a bundle that
/// never existed, and does not need to: nothing is touched, nothing is recycled, and the
/// answer is what a live inspection proves now. Anything still carrying the name belongs to a
/// bundle this request does not own, a prepared one or a newer one with the same short name,
/// and is refused exactly as before.
fn release_unrecorded(state: &State, slot: Slot) -> Result<bool, Error> {
    let short = slot.0.short_hex();
    let pin = state.broker.namespace_dir().join(&short);
    if nothing_remains(&BundleNames::new(&short), &pin)? {
        eprintln!(
            "soma-netd: release of bundle {short} has no ledger record and nothing in the kernel; answered complete"
        );
        // The record may have been pruned after a release that was answered incomplete, and
        // this is the first answer of complete its endpoints get.
        state.recovered().released(slot);
        return Ok(true);
    }
    Err(Error::NotAssigned)
}

/// Says why a release was not verified complete; reconciliation owns what is left.
fn log_release(record: &AssignmentRecord, evidence: &crate::ReleaseEvidence) {
    if let Some(usage) = evidence.usage {
        // The veth the counters lived on is gone, so this is the last time they can be reported.
        crate::snapshot::note_released(record, usage);
        eprintln!(
            "soma-netd: usage bundle={} bytes_out={} bytes_in={} packets_out={} packets_in={}",
            record.bundle.short_hex(),
            usage.bytes_out,
            usage.bytes_in,
            usage.packets_out,
            usage.packets_in
        );
    }
    if !evidence.complete {
        eprintln!("soma-netd: release incomplete: {evidence:?}");
    }
}
