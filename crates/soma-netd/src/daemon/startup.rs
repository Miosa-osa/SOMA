//! What a starting broker does with what the previous one left behind.
//!
//! A previous process leaves three things the kernel keeps: a prepared pool no ledger record
//! owns, the ruleset of any bundle whose egress window it had opened, and the translations of
//! published ports whose host endpoints it had reserved. All are settled here, and a failure to
//! settle any is reported and never stops the broker from serving. What a failure leaves unsafe
//! is refused or tried again instead: no bundle is given addresses until the ledger's live
//! leases are reserved, and a window that could not be closed is tried again while it serves.
//! The ledger's released records are also pruned here, at start and then for as long as the
//! broker serves.

use std::{
    collections::BTreeSet,
    sync::atomic::Ordering,
    thread::{Builder, Scope},
    time::Duration,
};

use crate::{
    Broker, BundleNames, Error, Step,
    bundle::roll_back,
    ingress, link,
    namespace::NetNamespace,
    nft,
    reconcile::{MAX_REAP_PER_START, ReapPlan, reap_plan},
    recover::{close, rebind_publications, unrestored::Unrestored},
};

use super::{State, endpoints::Endpoints, pool::prepare_worker};

pub(super) mod bases;
mod unreadable;
pub(super) use bases::{restore_again, restore_bases};

/// How long a released record is kept, so a peer that lost its reply can still replay the
/// release and be answered from it.
///
/// This is not a limit on how late a replay may come: a release replayed after its record was
/// pruned is answered by `teardown` from a live inspection of the kernel, which is the
/// condition `prune` required before it removed the record.
const RELEASE_RETENTION: Duration = Duration::from_secs(3600);
/// How often released records past their retention are removed.
const PRUNE_INTERVAL: Duration = Duration::from_secs(300);
/// How often a bundle the start could not put back to its base is tried again.
const RESTORE_RETRY: Duration = Duration::from_secs(5);
/// Descriptors a broker at its lease limit needs: a TAP and a namespace for each of 16,384
/// bundles, their reservations, and its connections.
const DESCRIPTORS_WANTED: libc::rlim_t = 65_536;

/// Workers that build bundles in parallel; the kernel commit each one waits on is a grace
/// period, so overlapping them is what makes the refill rate keep up with a burst of claims.
const PREPARE_WORKERS: usize = 4;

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
        // Nothing was reserved, so the broker builds no bundle and takes no claim until a
        // later read of the ledger succeeds; each bundle it is asked for reads it again. One
        // unreadable record is enough: only it says which addresses, zone and ports are taken.
        Err(error) => {
            eprintln!(
                "soma-netd: WARN: start could not reserve assigned bundles: {error}; no bundle is prepared until the ledger can be read"
            );
            for line in unreadable::lines(broker.ledger()) {
                eprintln!("soma-netd: WARN: {line}");
            }
        }
    }
    match reap_plan(broker) {
        Ok(plan) => plan,
        Err(error) => {
            eprintln!("soma-netd: start could not plan a reap of unassigned bundles: {error}");
            ReapPlan::default()
        }
    }
}

/// Starts the threads that work beside the listener until the daemon stops.
///
/// # Errors
///
/// Returns the refusal of a thread. Those started before it are still to be told to stop.
pub(super) fn background<'scope>(
    scope: &'scope Scope<'scope, '_>,
    state: &'scope State,
    plan: ReapPlan,
    unrestored: Unrestored,
) -> Result<(), Error> {
    let start = |work: Box<dyn FnOnce() + Send + 'scope>| {
        Builder::new()
            .spawn_scoped(scope, work)
            .map(drop)
            .map_err(|error| Error::io(Step::Thread, &error))
    };
    start(Box::new(|| reap(&state.broker, plan)))?;
    start(Box::new(|| prune_loop(state, unrestored)))?;
    for _ in 0..PREPARE_WORKERS {
        start(Box::new(|| prepare_worker(state)))?;
    }
    if let Some(config) = crate::snapshot::Config::from_env() {
        start(Box::new(move || {
            crate::snapshot::run(&state.broker, &config, &|interval| state.pause(interval));
        }))?;
    }
    Ok(())
}

/// Removes what `plan` named, up to the per-start limit, and reports what happened.
fn reap(broker: &Broker, plan: ReapPlan) {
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
/// Without this the endpoint has no owner. One that could not be bound for want of a socket is
/// free, so publishing claims are refused until it is bound or released; if the ledger cannot
/// be read at all, the broker does not know what is published and refuses them the same way
/// until it can. One whose port something else holds is tried again before every publishing
/// claim and on every prune pass, and until it is bound a claim is refused that port where it
/// reserves it. An assignment written before ports were recorded is compared at each port
/// its publications named and bound when they all named one; an automatic port of such an
/// assignment cannot be compared, and an assignment with one is only reported.
pub(super) fn rebind(broker: &Broker) -> Endpoints {
    match rebind_publications(broker.ledger(), &ingress::reserve_at) {
        Ok(rebound) => {
            if !rebound.failed.is_empty() {
                eprintln!(
                    "soma-netd: WARN: start could not reserve the published host ports of [{}]; their translations stay in the kernel without an owner until they can be bound or those bundles are released",
                    rebound.failed.join(",")
                );
            }
            if !rebound.starved.is_empty() {
                eprintln!(
                    "soma-netd: WARN: {} of them could not be given a socket; claims that publish a port are refused until they are bound or released",
                    rebound.starved.len()
                );
            }
            rebound.into()
        }
        Err(error) => {
            eprintln!(
                "soma-netd: WARN: start could not read the ledger to reserve published ports: {error}"
            );
            Endpoints::unread()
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
///
/// Each pass first gives up the recovered host endpoints of bundles that are released or
/// already pruned, so a release answered incomplete and never replayed does not keep its port
/// bound for the life of the process, and binds again the endpoints that have no owner.
/// It also tries again to remove each bundle that could neither be built nor rolled back.
/// Between passes, the bundles a start could not put back to their base are tried again, each
/// while its slot is held.
fn prune_loop(state: &State, mut unrestored: Unrestored) {
    loop {
        state
            .recovered()
            .settle(state.broker.ledger(), &state.reserve);
        match prune(&state.broker) {
            Ok(0) => {}
            Ok(removed) => eprintln!("soma-netd: pruned {removed} released ledger record(s)"),
            Err(error) => eprintln!("soma-netd: WARN: the ledger could not be pruned: {error}"),
        }
        let rolled_back = state.broker.roll_back_again(&|bundle| {
            !state.stopping.load(Ordering::Acquire) && roll_back(&state.broker, bundle)
        });
        if rolled_back != (0, 0) {
            let (gone, left) = rolled_back;
            eprintln!(
                "soma-netd: rolled back {gone} bundle(s) that could not be built; {left} left for the next pass"
            );
        }
        // A bundle the start left open is not left so for a whole prune interval.
        let mut waited = Duration::ZERO;
        while waited < PRUNE_INTERVAL {
            let step = if unrestored.is_empty() {
                PRUNE_INTERVAL.saturating_sub(waited)
            } else {
                RESTORE_RETRY
            };
            if !state.pause(step) {
                return;
            }
            waited += step;
            if !unrestored.is_empty() {
                restore_again(state, &mut unrestored, &close);
            }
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
        still_named(short, &pins, &links, &tables)
    })
}

/// Whether a namespace pin, a host veth or either of a bundle's host tables still carries its
/// short name. A released record is kept while one does, as the evidence reconciliation reports.
fn still_named(
    short: &str,
    pins: &BTreeSet<String>,
    links: &BTreeSet<String>,
    tables: &BTreeSet<String>,
) -> bool {
    let names = BundleNames::new(short);
    pins.contains(short)
        || links.contains(&names.host_veth)
        || tables.contains(&names.host_table)
        || tables.contains(&names.publication_table)
}

#[cfg(test)]
mod tests;
