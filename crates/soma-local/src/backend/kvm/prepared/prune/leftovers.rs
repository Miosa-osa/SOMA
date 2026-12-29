//! Entries an earlier prune moved out of the root and did not finish with.
//!
//! The run that moved one had chosen to remove it, and that choice may be out of date by now: a
//! sandbox may have started from it since, or somebody may have pinned it. Such an entry goes back
//! into the root, and any other is deleted.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

use super::{
    generation,
    policy::{Decision, Holders, Verdict, pinned},
    remove,
    survey::{State, Surveyed},
};
use crate::{PinSource, PruneReason};

/// What becomes of one leftover, and where it goes back to if it does.
pub(super) struct Leftover {
    pub(super) decision: Decision,
    pub(super) back: Option<PathBuf>,
}

/// Decides every leftover, in the order given.
///
/// One goes back only while the root has neither its name nor its reference, so what was prepared
/// in its place since is what counts. Of several with one reference the newest wanted one does.
pub(super) fn decide(
    root: &Path,
    entries: &[Surveyed],
    leftovers: &[Surveyed],
    pins: &BTreeMap<String, BTreeSet<PinSource>>,
    holders: &Holders,
) -> Vec<Leftover> {
    let mut decided: Vec<Leftover> = leftovers
        .iter()
        .map(|leftover| Leftover {
            decision: holders
                .refusal(generation(leftover))
                .unwrap_or_else(|| Decision::remove(PruneReason::Interrupted)),
            back: None,
        })
        .collect();
    let mut taken: BTreeSet<&str> = entries
        .iter()
        .filter_map(|entry| entry.reference.as_deref())
        .collect();
    let mut newest_first: Vec<_> = leftovers
        .iter()
        .enumerate()
        .filter_map(
            |(index, leftover)| match (&leftover.state, &leftover.reference) {
                (State::Certified { at, .. }, Some(reference)) => Some((*at, index, &**reference)),
                _ => None,
            },
        )
        .collect();
    newest_first.sort_unstable_by(|left, right| right.cmp(left));
    for (_, index, reference) in newest_first {
        let sources = pins.get(reference);
        let held = decided[index].decision.reason == PruneReason::HasInstances;
        if taken.contains(reference) || (sources.is_none() && !held) {
            continue;
        }
        let Some(back) = former_name(&leftovers[index].path).map(|name| root.join(name)) else {
            continue;
        };
        if std::fs::symlink_metadata(&back).is_ok() {
            continue;
        }
        taken.insert(reference);
        if let Some(sources) = sources {
            decided[index].decision = pinned(sources);
        }
        decided[index].back = Some(back);
    }
    decided
}

/// Does what was decided of one leftover.
pub(super) fn settle(leftover: &Surveyed, decided: &mut Leftover) {
    if let Some(back) = &decided.back {
        // No lookup reads the holding directory, so no cache holds a value of it.
        if let Err(error) = std::fs::rename(&leftover.path, back) {
            decided.decision = Decision::refuse(
                PruneReason::MoveFailed,
                vec![remove::stranded(&leftover.path, &error)],
            );
        }
    } else if decided.decision.verdict == Verdict::Remove
        && let Err(refusal) = remove::delete(&leftover.path)
    {
        decided.decision = refusal;
    }
}

/// The name an entry had in the root, which its move added the time to.
fn former_name(path: &Path) -> Option<&str> {
    let (name, moved_at) = path.file_name()?.to_str()?.rsplit_once('.')?;
    let whole = !name.is_empty() && moved_at.bytes().all(|byte| byte.is_ascii_digit());
    whole.then_some(name)
}
