//! Idempotent release in the specification order.
//!
//! Ingress, forwarding, conntrack zone, routes and addresses, veth, TAP, host ruleset,
//! namespace, reservations, and finally the ledger record; every step reports whether it removed
//! something, found it already absent, or failed, and a final live inspection decides
//! `complete`.
//!
//! The final inspection asks for the publication table by name alongside the host table and
//! the host veth, so a port mapping that outlived its Instance is a failed release rather than
//! an invisible one.
//!
//! Teardown is total rather than fail-fast: a step that fails is recorded and the remaining
//! steps still run, so one wedged tool can never leave the namespace, the veth, and the host
//! ruleset behind. An incomplete release writes no ledger release record, so reconciliation
//! still owns the remains and a replayed release retries exactly the steps that failed.
//!
//! The namespace pin goes after everything that is named by the bundle in the host's own
//! namespace, because it is what proves to the next start that a bundle no record names is this
//! broker's. A broker killed before that leaves the pin, and what remains is removed then.
//!
//! The ledger record is the last step and counts like the others: a release whose record could
//! not be written is not complete, and its replay writes it. Exactly one release of an
//! assignment writes that record, and only that one is `recyclable`, so a lease index and a
//! conntrack zone are handed to the next bundle once and never by a replay.

use std::{os::fd::OwnedFd, path::Path};

use crate::{
    Assigned, AssignmentRecord, Broker, BundleId, BundleNames, CleanupGeneration, ConntrackZone,
    Error, PortReservation, SterileBundle,
    ledger::ReleaseOutcome,
    link,
    namespace::{NetNamespace, Unpinned},
    netlink, nft, sysctl,
};

/// The disposition of one release step.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StepResult {
    /// The resource was removed now.
    Removed,
    /// The resource was already absent.
    AlreadyAbsent,
    /// The resource disappears with its parent object.
    RemovedWithParent,
    /// The step was skipped because a prerequisite was absent.
    Skipped,
    /// The step failed; the resource may still exist.
    Failed,
}

/// What release did, in order.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReleaseEvidence {
    /// Port reservations dropped.
    pub ingress: usize,
    /// The publication table carrying every published translation.
    pub published: StepResult,
    /// Forwarding disabled inside the namespace.
    pub forwarding: StepResult,
    /// Conntrack zone flushed on the host.
    pub conntrack: StepResult,
    /// Routes and addresses.
    pub routes: StepResult,
    /// The veth pair.
    pub veth: StepResult,
    /// The TAP descriptor.
    pub tap: StepResult,
    /// The host ruleset.
    pub host_ruleset: StepResult,
    /// The namespace pin.
    pub namespace: StepResult,
    /// Whether the ledger holds a release record for the bundle after this release.
    pub ledger: bool,
    /// Whether the final live inspection found no owned resource and every step succeeded,
    /// the ledger record included when the bundle had an assignment.
    pub complete: bool,
    /// Whether this release is the one that ended the bundle's ownership: it is complete, and
    /// it wrote the release record itself or the ledger never held an assignment to release.
    /// Only such a release may recycle the lease index and the zone; a replay of a release
    /// already recorded finds them possibly held by a newer bundle.
    pub recyclable: bool,
    /// The first step failure, if any; the later steps ran regardless.
    pub failure: Option<Error>,
    /// What the bundle carried, when it was read before teardown. Absent for a bundle that
    /// was never assigned or whose namespace could not be entered.
    pub usage: Option<crate::Usage>,
}

/// Releases one assigned bundle.
#[must_use]
pub fn release(broker: &Broker, assigned: Assigned) -> ReleaseEvidence {
    let Assigned {
        bundle,
        reservations,
        ..
    } = assigned;
    // Read first: teardown removes the veth the counters live on. A failed read costs the
    // report, never the release.
    let usage = crate::usage::read(&bundle.namespace, &bundle.names.sandbox_veth).ok();
    let mut evidence = release_bundle(broker, bundle, reservations, true);
    evidence.usage = usage;
    evidence
}

/// Releases one sterile bundle that was never assigned.
#[must_use]
pub fn release_sterile(
    broker: &Broker,
    bundle: SterileBundle,
    reservations: Vec<PortReservation>,
) -> ReleaseEvidence {
    // A sterile bundle normally has no assignment; one whose assignment failed half way may.
    release_bundle(broker, bundle, reservations, false)
}

fn release_bundle(
    broker: &Broker,
    bundle: SterileBundle,
    reservations: Vec<PortReservation>,
    assigned: bool,
) -> ReleaseEvidence {
    let SterileBundle {
        id,
        generation,
        names,
        namespace,
        tap,
        zone,
        ..
    } = bundle;
    let path = namespace.path().to_path_buf();
    drop(namespace);
    let mut evidence = teardown(&names, zone, &path, Some(tap), reservations);
    record(broker, (id, generation), assigned, &mut evidence);
    evidence
}

/// Releases whatever the ledger record still owns after a crash; the TAP descriptor is gone
/// with the process that held it.
#[must_use]
pub fn release_record(broker: &Broker, record_entry: &AssignmentRecord) -> ReleaseEvidence {
    let names = BundleNames::new(&record_entry.bundle.short_hex());
    let path = broker.namespace_dir().join(record_entry.bundle.short_hex());
    // Read first, as `release` does and through the same pin the usage snapshot reads: after a
    // broker restart every live bundle is released from its record, and its final counters
    // would otherwise never be reported. A failed read costs the report, never the release.
    let usage = NetNamespace::open(&path)
        .and_then(|namespace| crate::usage::read(&namespace, &names.sandbox_veth))
        .ok();
    let mut evidence = teardown(&names, record_entry.zone, &path, None, Vec::new());
    record(
        broker,
        (record_entry.bundle, record_entry.generation),
        true,
        &mut evidence,
    );
    evidence.usage = usage;
    evidence
}

/// Writes the release record of a complete teardown and settles what that makes of it.
///
/// `assigned` says the caller released a bundle the ledger must name. For such a bundle a
/// missing assignment is not this release's to recycle, and for a sterile one it is the
/// ordinary case.
fn record(
    broker: &Broker,
    slot: (BundleId, CleanupGeneration),
    assigned: bool,
    evidence: &mut ReleaseEvidence,
) {
    if !evidence.complete {
        return;
    }
    match broker.ledger().record_release(slot.0, slot.1) {
        Ok(ReleaseOutcome::Recorded) => {
            evidence.ledger = true;
            evidence.recyclable = true;
        }
        Ok(ReleaseOutcome::AlreadyPresent) => evidence.ledger = true,
        Err(Error::NotAssigned) => evidence.recyclable = !assigned,
        Err(error) => {
            // The kernel is clean but the record is not durable, so the assignment still
            // looks live to a restart. The release is not complete and its replay writes it.
            evidence.complete = false;
            evidence.failure = Some(error);
        }
    }
}

/// Whether no kernel object and no pin carries these names.
pub(crate) fn nothing_remains(names: &BundleNames, pin: &Path) -> Result<bool, Error> {
    Ok(!pin.exists()
        && !link::list_links()?.contains(&names.host_veth)
        && !nft::table_exists(&names.host_table)?
        && !nft::table_exists(&names.publication_table)?)
}

pub(crate) fn teardown(
    names: &BundleNames,
    zone: ConntrackZone,
    pin: &Path,
    tap: Option<OwnedFd>,
    reservations: Vec<PortReservation>,
) -> ReleaseEvidence {
    let ingress = reservations.len();
    drop(reservations);
    let mut failure = None;
    // Ingress goes first, and it goes as one object: deleting the publication table removes
    // every translation this bundle installed in a single transaction, so no window exists in
    // which one mapping outlives the release of another. The per-link `route_localnet` a
    // loopback publication needed is not unset here because it is a property of the veth,
    // which this teardown deletes outright a few steps later.
    let published = step(&mut failure, || {
        Ok(removed(nft::delete_table(&names.publication_table)?))
    });
    let forwarding = step(&mut failure, || {
        if !pin.exists() {
            return Ok(StepResult::Skipped);
        }
        NetNamespace::open(pin)?.within(|| sysctl::set_forwarding(false))?;
        Ok(StepResult::Removed)
    });
    // This forgets what the guest opened, which is all that is in the zone. A connection to a
    // published port arrives from elsewhere and is tracked outside it. The kernel drops that one
    // when the veth goes, below, because the publication table masquerades it out of that veth
    // (`firewall/publish.rs`); without that masquerade it would outlive this bundle and could
    // reach the next holder of the guest's address.
    let conntrack = step(&mut failure, || {
        nft::flush_zone(zone).map(|()| StepResult::Removed)
    });
    let veth = step(&mut failure, || {
        Ok(removed(netlink::delete_link(&names.host_veth)?))
    });
    let tap = match tap {
        Some(fd) => {
            drop(fd);
            StepResult::Removed
        }
        None => StepResult::Skipped,
    };
    let host_ruleset = step(&mut failure, || {
        Ok(removed(nft::delete_table(&names.host_table)?))
    });
    let namespace = step(&mut failure, || {
        Ok(match NetNamespace::unpin(pin)? {
            Unpinned::Removed => StepResult::Removed,
            Unpinned::AlreadyAbsent => StepResult::AlreadyAbsent,
        })
    });
    let inspected = step(&mut failure, || {
        Ok(if nothing_remains(names, pin)? {
            StepResult::Removed
        } else {
            StepResult::Failed
        })
    });
    ReleaseEvidence {
        ingress,
        published,
        forwarding,
        conntrack,
        routes: StepResult::RemovedWithParent,
        veth,
        tap,
        host_ruleset,
        namespace,
        ledger: false,
        complete: failure.is_none() && inspected == StepResult::Removed,
        recyclable: false,
        failure,
        usage: None,
    }
}

/// Runs one teardown step, recording the first failure and never aborting the sequence.
fn step(
    failure: &mut Option<Error>,
    run: impl FnOnce() -> Result<StepResult, Error>,
) -> StepResult {
    match run() {
        Ok(result) => result,
        Err(error) => {
            failure.get_or_insert(error);
            StepResult::Failed
        }
    }
}

const fn removed(deleted: bool) -> StepResult {
    if deleted {
        StepResult::Removed
    } else {
        StepResult::AlreadyAbsent
    }
}

#[cfg(test)]
mod tests;
