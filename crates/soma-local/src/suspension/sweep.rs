//! Removing what outlived its use: plaintext a crash left behind, and expired Suspensions.
//!
//! A runtime sweeps when it opens, which is when a crash is recovered from, and one thread of the
//! process sweeps the root from then on, so a Suspension nobody resumes is gone soon after it
//! expires. Everything here skips what a living process holds.

use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::{Mutex, PoisonError},
    thread,
    time::Duration,
};

use soma_hostd::{SuspensionId, suspension::store::StoreError};

use super::{
    custody::{Claim, Mark, entries, remove_abandoned, remove_tree, report},
    grace::Moment,
    spent::{KEPT_FOR, MAX_KEPT},
    store::{Suspensions, now_unix, parse_id},
};

/// How often a process looks for expired Suspensions.
const INTERVAL: Duration = Duration::from_mins(10);

/// Sweeps the Suspensions of `state_root` now, and from here on in the background.
pub(crate) fn begin(state_root: &Path) {
    static SWEPT: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());

    Suspensions::at(state_root).sweep_on_open(Moment::now().as_ref());
    let first = SWEPT
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(state_root.to_path_buf());
    if !first {
        return;
    }
    let root = state_root.to_path_buf();
    let started = thread::Builder::new()
        .name("soma-suspension-sweep".to_owned())
        .spawn(move || {
            loop {
                thread::sleep(INTERVAL);
                Suspensions::at(&root).sweep(Moment::now().as_ref());
            }
        });
    if let Err(error) = started {
        eprintln!("soma: expired suspensions are only swept at a restart: {error}");
    }
}

/// What a sweep makes of one Suspension.
enum Judged {
    /// It can be resumed, or what became of it cannot be told now.
    Stays,
    /// The clock says that it expired, at this time.
    Expired(u64),
    /// Nothing may be resumed from it any more, whatever the clock says.
    Ended,
}

impl Suspensions {
    /// Sweeps as a runtime opens, at the moment `now` of the host.
    ///
    /// A host that has just started may not have set its clock yet, and what a wrong clock
    /// destroys never comes back. The clock is believed once the host was up for one interval,
    /// right or not, so a host that never sets it still destroys what expired.
    pub(super) fn sweep_on_open(&self, now: Option<&Moment>) {
        self.sweep_judging(now, now.is_none_or(|now| now.uptime >= INTERVAL));
    }

    /// Removes abandoned plaintext, interrupted seals, spent Suspensions, and expired ones that
    /// were kept for their hour.
    ///
    /// One that cannot be removed is named on the log and tried again next time, and keeps nothing
    /// after it from going.
    pub(super) fn sweep(&self, now: Option<&Moment>) {
        self.sweep_judging(now, true);
    }

    fn sweep_judging(&self, now: Option<&Moment>, clock_is_set: bool) {
        if !self.root.exists() {
            return;
        }
        for (what, swept) in [
            ("staged plaintext", self.sweep_plaintext("staging")),
            ("opened plaintext", self.sweep_plaintext("open")),
            ("interrupted seals", self.sweep_partials()),
            ("ended suspensions", self.sweep_ended(now, clock_is_set)),
            (
                "spent suspensions",
                self.forget_spent(MAX_KEPT, clock_is_set.then_some(KEPT_FOR)),
            ),
        ] {
            if let Err(error) = swept {
                eprintln!("soma: suspension sweep of {what}: {error}");
            }
        }
    }

    fn sweep_plaintext(&self, kind: &str) -> std::io::Result<()> {
        remove_abandoned(&self.gate(), &self.root.join(kind))
    }

    /// Removes the seals that never became a Suspension, with their keys and sidecars.
    ///
    /// A seal holds its staging directory from before its first file until its last rename, so
    /// once that directory is gone whatever is still partial is abandoned.
    fn sweep_partials(&self) -> std::io::Result<()> {
        let named =
            |path: &Path, suffix: &str| parse_id(path.file_name()?.to_str()?.strip_suffix(suffix)?);
        let partial = entries(&self.root)?
            .into_iter()
            .filter_map(|path| named(&path, ".partial"));
        let kept = entries(&self.root.join("kept"))?
            .into_iter()
            .filter_map(|path| named(&path, ".json").or_else(|| named(&path, ".tmp")));
        for id in partial.chain(kept).collect::<BTreeSet<_>>() {
            let here = (self.staging_path(id).try_exists(), self.holds(id));
            if !matches!(here, (Ok(false), Ok(false))) {
                continue;
            }
            let partial = self.root.join(format!("{}.partial", id.hex()));
            let removed = remove_tree(&partial)
                .map_err(|error| error.to_string())
                .and_then(|()| {
                    let _ignored = std::fs::remove_file(self.kept_path(id).with_extension("tmp"));
                    self.remove(id)
                });
            if let Err(error) = removed {
                report(&partial, &error);
            }
        }
        Ok(())
    }

    /// Destroys the Suspensions that were resumed or had their hour after they expired, and the
    /// claims on ones gone.
    fn sweep_ended(&self, now: Option<&Moment>, clock_is_set: bool) -> std::io::Result<()> {
        let claimed = entries(&self.root.join("claims"))?;
        let ids = entries(&self.root)?
            .into_iter()
            .chain(claimed)
            .filter_map(|path| parse_id(path.file_name()?.to_str()?))
            .collect::<BTreeSet<_>>();
        for id in ids {
            // Looked at before it is claimed, so a sweep never stands in the way of a resume.
            let marked = self.claim_path(id).metadata().is_ok_and(|it| it.len() > 0);
            let noted = self.expired_path(id).exists();
            if !marked && !noted && matches!(self.judge(id, None, clock_is_set), Judged::Stays) {
                continue;
            }
            // One in use is judged again once its holder is done with it.
            let Ok(mut claim) = self.claim(id) else {
                continue;
            };
            let ended = claim.mark().map_err(|error| error.to_string());
            let removed = ended.and_then(|mark| {
                if let Some(mark) = mark.as_ref().filter(|mark| mark.ran) {
                    return self.destroy_resumed(claim, mark);
                }
                match self.judge(id, mark.as_ref(), clock_is_set) {
                    Judged::Ended => return self.destroy_claimed(claim),
                    Judged::Expired(at) if self.kept_its_hour(id, at, now) => {
                        return self.destroy_claimed(claim);
                    }
                    Judged::Expired(at) => self.note_expired(id, at, now),
                    Judged::Stays => self.forget_expired(id),
                }
                .map_err(|error| error.to_string())
            });
            if let Err(error) = removed {
                report(&self.root.join(id.hex()), &error);
            }
        }
        Ok(())
    }

    /// What became of `id`. A damaged header is left for the platform to discard, and what cannot
    /// be looked up now is judged at the next sweep.
    ///
    /// A Suspension gets its name with its header in it and its key recorded, so one that is here
    /// without either is what an interrupted destruction left.
    fn judge(&self, id: SuspensionId, mark: Option<&Mark>, clock_is_set: bool) -> Judged {
        if mark.is_some_and(|mark| mark.ran) || matches!(self.holds(id), Ok(false)) {
            return Judged::Ended;
        }
        let store = self.store();
        if matches!(store.has_key(id), Ok(false)) {
            return Judged::Ended;
        }
        match store.header(id) {
            Ok(header) if clock_is_set && header.expired_at(now_unix()) => {
                Judged::Expired(header.expires_unix)
            }
            Err(StoreError::Missing) => Judged::Ended,
            Ok(_) | Err(_) => Judged::Stays,
        }
    }

    /// The Suspensions a resume that died was launching, each claimed by this caller.
    pub(crate) fn interrupted(&self) -> Vec<(Claim, Mark)> {
        entries(&self.root.join("claims"))
            .unwrap_or_default()
            .into_iter()
            .filter(|path| path.metadata().is_ok_and(|claim| claim.len() > 0))
            .filter_map(|path| parse_id(path.file_name()?.to_str()?))
            .filter_map(|id| {
                let mut claim = self.claim(id).ok()?;
                let mark = claim.mark().ok()??;
                Some((claim, mark))
            })
            .collect()
    }
}
