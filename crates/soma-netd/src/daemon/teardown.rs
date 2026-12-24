//! A release request: one verified teardown, answered only to the peer that claimed it.
//!
//! A release first waits a bounded moment for the request path to go quiet and then holds one
//! teardown permit, so a burst of releases neither stalls claims nor overruns the tool deadline.
//! It also waits for any other request working on the same bundle, so it never tears down an
//! assignment an activation or an egress change is holding.
//! A bundle only the ledger still names, as every live Machine is after a broker restart, is
//! released from its durable record, and only to the peer that record names.
//! A record that is already released is answered from the record alone: its kernel objects were
//! verified gone when the release was written, so anything carrying those names now is not its.
//! Only the release that writes the release record recycles the lease and the zone.
//! The host endpoints a start bound again for a bundle are given up by every release of it that
//! is answered complete, because the request that wrote the record may have been answered
//! incomplete when the record could not be made durable.
//! A bundle the ledger no longer names, because its released record was pruned or because it
//! never existed, has no owner to check and nothing to recycle; its release is answered as
//! complete only when a live inspection finds no pin and no kernel object under its name, which
//! is the condition pruning itself required, and is refused as not assigned otherwise.
//! Answered complete, it gives up the bundle's recovered host endpoints like any other release.

use std::time::Duration;

use crate::{
    BundleNames, Error, PeerIdentity, Reply, error_code, release, release::nothing_remains,
    release_record,
};

use super::{Owned, Slot, State, operation_of};

/// The longest a release waits for the request path to go quiet before it runs anyway.
const RELEASE_PATIENCE: Duration = Duration::from_millis(500);
/// The longest a release or an egress change waits for another request that is working on the
/// same bundle.
pub(super) const HOLD_PATIENCE: Duration = Duration::from_secs(10);

pub(super) fn release_request(state: &State, peer: PeerIdentity, slot: Slot) -> Reply {
    state.traffic.wait_quiet(RELEASE_PATIENCE);
    // A peer that does not own the live assignment is refused inside `hold` and holds nothing,
    // so the hold this ends is always this request's own.
    let result = state
        .hold(slot, peer.uid(), HOLD_PATIENCE)
        .and_then(|held| {
            let released = release_held(state, peer, slot, held);
            state.settle(slot);
            released
        });
    match result {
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
    }
}

/// Releases a slot this request holds, and answers whether the release is verified complete.
fn release_held(
    state: &State,
    peer: PeerIdentity,
    slot: Slot,
    held: Option<Owned>,
) -> Result<bool, Error> {
    let Some(owned) = held else {
        return release_recorded(state, peer, slot);
    };
    let _turn = state.teardowns.acquire();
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
    Ok(evidence.complete)
}

/// Releases a bundle only the ledger names.
fn release_recorded(state: &State, peer: PeerIdentity, slot: Slot) -> Result<bool, Error> {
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
        // Nothing in the kernel is touched: names are the short form of the identity, and a
        // lease index or zone this record once held may belong to a newer bundle now.
        state.forget(operation);
        state.recovered().released(slot);
        return Ok(true);
    }
    let _turn = state.teardowns.acquire();
    let evidence = release_record(&state.broker, &entry.record);
    log_release(&entry.record, &evidence);
    if evidence.complete {
        state.forget(operation);
        // The translations are verified gone, so the endpoints a start bound again for them
        // have nothing left to stand for, whichever request wrote the release record.
        state.recovered().released(slot);
    }
    if evidence.recyclable {
        // This is the release that wrote the record, so it is the one that recycles.
        state.recycle(&entry.record);
    }
    Ok(evidence.complete)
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
fn log_release(record: &crate::AssignmentRecord, evidence: &crate::ReleaseEvidence) {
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
