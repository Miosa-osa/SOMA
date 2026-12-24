//! Closing the egress windows a previous process left open, at start and for as long as any
//! of them could not be closed.

use crate::{
    AssignmentRecord, Broker, Error,
    daemon::{State, custody::Earlier},
    recover::{
        RestoreReport, restore_base_rulesets,
        unrestored::{Attempt, Close, Unrestored},
    },
};

/// Puts every bundle claimed with no egress back to its base ruleset.
///
/// A window that was open when the previous broker ended has no timer and no record now, and the
/// kernel kept its ruleset. Every bundle claimed with no egress is put back to that base before
/// the first request is served, or has its forwarding switched off. A bundle for which neither
/// worked or whose record could not be read, and every bundle when the ledger could not be
/// listed, is still as open as it was: it is returned here and tried again by [`super::prune_loop`] until it is closed or released.
pub(in crate::daemon) fn restore_bases(broker: &Broker) -> Unrestored {
    match restore_base_rulesets(broker) {
        Ok(report) => {
            report_restore("start", &report);
            Unrestored::of(&report)
        }
        Err(error) => {
            eprintln!(
                "soma-netd: WARN: start could not read the ledger to restore denied bundles: {error}; their egress windows stay as they were until it can"
            );
            Unrestored::unread()
        }
    }
}

fn report_restore(pass: &str, report: &RestoreReport) {
    eprintln!(
        "soma-netd: {pass} restored {} denied bundle(s) to their base; forwarding switched off for [{}]; could not restore [{}]",
        report.restored.len(),
        report.forwarding_off.join(","),
        report.failed.join(",")
    );
    if !report.failed.is_empty() {
        eprintln!(
            "soma-netd: WARN: [{}] keep any egress window they had; they are tried again",
            report.failed.join(",")
        );
    }
    if !report.unreadable.is_empty() {
        eprintln!(
            "soma-netd: WARN: the records of [{}] cannot be read; an egress window one of them had stays open until its record can be read or its network is removed",
            report.unreadable.join(",")
        );
    }
}

/// Tries again every bundle a start left open, and reports a pass that closed one.
///
/// The start ran before the control socket was bound; this runs beside requests. So each
/// bundle's slot is taken first, as by every request that works on a bundle: a release of the
/// same bundle waits for this, or this leaves the bundle for the next pass.
pub(in crate::daemon) fn restore_again(
    state: &State,
    unrestored: &mut Unrestored,
    close: Close<'_>,
) {
    let report = unrestored.retry(&state.broker, &|record| close_held(state, record, close));
    if !report.restored.is_empty() || !report.forwarding_off.is_empty() {
        report_restore("retry", &report);
    }
}

/// Puts one bundle a previous process assigned back to its base while holding its slot.
///
/// The record was listed before the slot was taken, and a release may have completed in
/// between: it wrote the release record and gave the lease and the zone to another bundle. So
/// the ledger is asked again once the slot is held, and a released bundle is not touched.
pub(in crate::daemon) fn close_held(
    state: &State,
    record: &AssignmentRecord,
    close: Close<'_>,
) -> Attempt {
    match state.hold_earlier(record) {
        Earlier::Held => {}
        Earlier::Busy => return Attempt::Later,
        Earlier::Ours => return Attempt::Dropped,
    }
    let slot = (record.bundle, record.generation);
    let attempt = match state.broker.ledger().lookup(slot.0, slot.1) {
        Ok(entry) if !entry.released => Attempt::Tried(close(&state.broker, record)),
        Ok(_) | Err(Error::NotAssigned) => Attempt::Dropped,
        Err(_) => Attempt::Later,
    };
    state.settle(slot);
    attempt
}
