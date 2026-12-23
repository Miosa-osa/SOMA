//! What a starting broker does with what the previous one left behind.
//!
//! A previous process leaves three things the kernel keeps: a prepared pool no ledger record
//! owns, the ruleset of any bundle whose egress window it had opened, and the translations of
//! published ports whose host endpoints it had reserved. All are settled here, and a failure to
//! settle any is reported and never stops the broker from serving.
//! The ledger's released records are also pruned here, at start and then for as long as the
//! broker serves.

use std::{
    collections::{BTreeMap, BTreeSet},
    time::Duration,
};

use crate::{
    Broker, BundleNames, Error, PortReservation, Step, link,
    namespace::NetNamespace,
    nft,
    reconcile::{MAX_REAP_PER_START, ReapPlan, reap_plan},
    recover::{rebind_publications, restore_base_rulesets},
};

use super::{Slot, State};

/// How long a released record is kept, so a peer that lost its reply can still replay the
/// release and be answered from it.
///
/// This is not a limit on how late a replay may come: a release replayed after its record was
/// pruned is answered by `teardown` from a live inspection of the kernel, which is the
/// condition `prune` required before it removed the record.
const RELEASE_RETENTION: Duration = Duration::from_secs(3600);
/// How often released records past their retention are removed.
const PRUNE_INTERVAL: Duration = Duration::from_secs(300);
/// Descriptors a broker at its lease limit needs: a TAP and a namespace for each of 16,384
/// bundles, their reservations, and its connections.
const DESCRIPTORS_WANTED: libc::rlim_t = 65_536;

/// Decides which unassigned bundles to reap, before this process builds any of its own.
///
/// The pool a previous process prepared has no ledger owner. What to remove is decided now,
/// before this process builds any bundle, so removal can run beside the listener without being
/// able to name one of its own. A failure to decide must not stop egress brokering, so it is
/// reported and the daemon starts anyway.
pub(super) fn plan_reap(broker: &Broker) -> ReapPlan {
    // What the ledger still names keeps its addresses and zone; this process must not hand them
    // out again before it builds its first bundle (SOMA#238).
    match broker.reserve_assigned() {
        Ok(reserved) => eprintln!("soma-netd: start reserved {reserved} assigned bundle(s)"),
        Err(error) => eprintln!("soma-netd: start could not reserve assigned bundles: {error}"),
    }
    match reap_plan(broker) {
        Ok(plan) => plan,
        Err(error) => {
            eprintln!("soma-netd: start could not plan a reap of unassigned bundles: {error}");
            ReapPlan::default()
        }
    }
}

/// Puts every bundle claimed with no egress back to its base ruleset.
///
/// A window that was open when the previous broker ended has no timer and no record now, and the
/// kernel kept its ruleset. Every bundle claimed with no egress is put back to that base before
/// the first request is served, so a restart can only close, never leave open.
pub(super) fn restore_bases(broker: &Broker) {
    match restore_base_rulesets(broker) {
        Ok(report) => eprintln!(
            "soma-netd: start restored {} denied bundle(s) to their base; forwarding switched off for [{}]; could not restore [{}]",
            report.restored.len(),
            report.forwarding_off.join(","),
            report.failed.join(",")
        ),
        Err(error) => eprintln!(
            "soma-netd: WARN: start could not read the ledger to restore denied bundles: {error}"
        ),
    }
}

/// Removes what `plan` named, up to the per-start limit, and reports what happened.
pub(super) fn reap(broker: &Broker, plan: ReapPlan) {
    let report = plan.execute(broker, MAX_REAP_PER_START);
    eprintln!(
        "soma-netd: start reaped {} unassigned bundle(s); in use [{}]; failed [{}]; deferred {}",
        report.removed.len(),
        report.in_use.join(","),
        report.failed.join(","),
        report.deferred.len()
    );
    if !report.foreign.is_empty() {
        eprintln!(
            "soma-netd: WARN: kernel objects with the broker's naming and no pin of ours were left alone (another broker, or a bundle whose pin is gone): [{}]",
            report.foreign.join(",")
        );
    }
    if !report.failed.is_empty() {
        eprintln!(
            "soma-netd: WARN: could not fully remove [{}]; they keep their pin and are retried at the next start",
            report.failed.join(",")
        );
    }
}

/// Binds again the host endpoint of every published port a previous process left translating.
///
/// Without this the endpoint has no owner, and a later claim could reserve the same port and
/// install a second translation behind the first.
pub(super) fn rebind(broker: &Broker) -> BTreeMap<Slot, Vec<PortReservation>> {
    match rebind_publications(broker) {
        Ok(rebound) => {
            if !rebound.failed.is_empty() {
                eprintln!(
                    "soma-netd: WARN: start could not reserve the published host ports of [{}]; their translations stay in the kernel without an owner until those bundles are released",
                    rebound.failed.join(",")
                );
            }
            rebound.held
        }
        Err(error) => {
            eprintln!(
                "soma-netd: WARN: start could not read the ledger to reserve published ports: {error}"
            );
            BTreeMap::new()
        }
    }
}

/// Whether an accept failed because the process or the host ran out of descriptors or memory.
pub(super) const fn exhausted(error: &Error) -> bool {
    matches!(
        error,
        Error::Kernel {
            step: Step::Socket,
            errno: libc::EMFILE | libc::ENFILE | libc::ENOBUFS | libc::ENOMEM,
        }
    )
}

/// Raises the soft descriptor limit to the hard one.
///
/// Every assignment holds descriptors for as long as its Machine runs, so the usual soft limit
/// of 1024 is reached after a few hundred sandboxes.
pub(super) fn raise_descriptor_limit() {
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: `getrlimit` writes one `rlimit` through a valid, exclusive pointer to `limit`.
    let read = unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &raw mut limit) };
    if read == 0 && limit.rlim_cur < limit.rlim_max {
        let raised = libc::rlimit {
            rlim_cur: limit.rlim_max,
            rlim_max: limit.rlim_max,
        };
        // SAFETY: `setrlimit` only reads the fully initialised `raised`, which lives across
        // the call.
        if unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &raw const raised) } == 0 {
            limit = raised;
        }
    }
    if read != 0 || limit.rlim_cur < DESCRIPTORS_WANTED {
        eprintln!(
            "soma-netd: WARN: the descriptor limit is {} and could not be raised to {DESCRIPTORS_WANTED}; claims will be refused when it is reached",
            limit.rlim_cur
        );
    }
}

/// Removes released ledger records past their retention, now and then every interval, until
/// the daemon stops.
pub(super) fn prune_loop(state: &State) {
    loop {
        match prune(&state.broker) {
            Ok(0) => {}
            Ok(removed) => eprintln!("soma-netd: pruned {removed} released ledger record(s)"),
            Err(error) => eprintln!("soma-netd: WARN: the ledger could not be pruned: {error}"),
        }
        if !state.pause(PRUNE_INTERVAL) {
            return;
        }
    }
}

/// Prunes released records no kernel object still carries the name of.
fn prune(broker: &Broker) -> Result<usize, Error> {
    let pins: BTreeSet<String> = NetNamespace::list(broker.namespace_dir())?
        .into_iter()
        .collect();
    let links: BTreeSet<String> = link::list_links()?.into_iter().collect();
    let tables: BTreeSet<String> = nft::list_tables()?.into_iter().collect();
    broker.ledger().prune_released(RELEASE_RETENTION, &|short| {
        let names = BundleNames::new(short);
        pins.contains(short)
            || links.contains(&names.host_veth)
            || tables.contains(&names.host_table)
            || tables.contains(&names.publication_table)
    })
}
