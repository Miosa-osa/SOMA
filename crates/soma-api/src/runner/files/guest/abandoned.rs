//! The siblings of writes that never ended, because this service was killed while it filled them.

use std::{
    collections::HashMap,
    sync::{Mutex, OnceLock, PoisonError},
    time::{Duration, Instant},
};

use soma::{FileKind, InstanceId};

use super::{GuestFiles, Stop, list, remove, stat, transfer::is_temporary_name};
use crate::runner::files::path::GuestPath;

/// For how many seconds nothing was written to a sibling whose write is over. One that is still
/// being filled gets a transfer far more often, also from another process.
const ABANDONED_AFTER: u64 = 60 * 60;

/// The most siblings one write removes; the next one goes on.
const MOST: usize = 16;

/// How long a directory that was swept clean skips re-listing on later writes.
///
/// Abandoned siblings only become eligible after [`ABANDONED_AFTER`], and a live runner removes
/// its own siblings on rename or discard. Re-sweeping at most once an hour per `(instance, dir)`
/// keeps repeated writes on the fast path while still catching leftovers after a runner restart.
const CLEAN_COOLDOWN: Duration = Duration::from_secs(ABANDONED_AFTER);

/// Shorter cooldown when a sweep saw temporary siblings that were not yet old enough to remove
/// (or more than [`MOST`] of them), or when listing was refused, so concurrent writes do not
/// repeatedly list the directory while an upload is in flight.
const RETRY_COOLDOWN: Duration = Duration::from_secs(60);

/// Upper bound on cached `(instance, directory)` sweep records so memory stays bounded.
const MAX_SWEPT_ENTRIES: usize = 4096;

/// Outcome of sweeping abandoned siblings in one directory.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Sweep {
    /// How many abandoned siblings were removed.
    pub(super) removed: usize,
    /// Whether any temporary sibling other than `fresh` still remains in the directory.
    pub(super) remaining: bool,
}

#[derive(Default)]
struct SweptCache {
    by_instance: HashMap<InstanceId, HashMap<String, (Instant, bool)>>,
    entries: usize,
}

impl SweptCache {
    fn should_sweep(&self, instance: &InstanceId, directory: &str, now: Instant) -> bool {
        let Some((swept_at, clean)) = self
            .by_instance
            .get(instance)
            .and_then(|dirs| dirs.get(directory))
        else {
            return true;
        };
        let cooldown = if *clean {
            CLEAN_COOLDOWN
        } else {
            RETRY_COOLDOWN
        };
        now.saturating_duration_since(*swept_at) >= cooldown
    }

    fn mark_swept(&mut self, instance: &InstanceId, directory: &str, clean: bool, now: Instant) {
        if self.entries >= MAX_SWEPT_ENTRIES {
            self.prune_expired(now);
            if self.entries >= MAX_SWEPT_ENTRIES {
                self.by_instance.clear();
                self.entries = 0;
            }
        }
        let dirs = self.by_instance.entry(instance.clone()).or_default();
        if dirs.insert(directory.to_owned(), (now, clean)).is_none() {
            self.entries += 1;
        }
    }

    fn prune_expired(&mut self, now: Instant) {
        let mut kept = 0;
        self.by_instance.retain(|_, dirs| {
            dirs.retain(|_, (swept_at, clean)| {
                let cooldown = if *clean {
                    CLEAN_COOLDOWN
                } else {
                    RETRY_COOLDOWN
                };
                now.saturating_duration_since(*swept_at) < cooldown
            });
            kept += dirs.len();
            !dirs.is_empty()
        });
        self.entries = kept;
    }
}

static SWEPT: OnceLock<Mutex<SweptCache>> = OnceLock::new();

fn swept_cache() -> &'static Mutex<SweptCache> {
    SWEPT.get_or_init(|| Mutex::new(SweptCache::default()))
}

/// Whether `directory` on `instance` is due an abandoned-sibling sweep.
pub(super) fn should_sweep(instance: &InstanceId, directory: &GuestPath) -> bool {
    let cache = swept_cache().lock().unwrap_or_else(PoisonError::into_inner);
    cache.should_sweep(instance, directory.as_str(), Instant::now())
}

/// Records that `directory` on `instance` was just swept; `clean` is true when no other
/// temporary siblings remained.
pub(super) fn mark_swept(instance: &InstanceId, directory: &GuestPath, clean: bool) {
    let mut cache = swept_cache().lock().unwrap_or_else(PoisonError::into_inner);
    cache.mark_swept(instance, directory.as_str(), clean, Instant::now());
}

/// Removes the abandoned siblings in the directory of `fresh`, a file that was made just now.
///
/// `fresh` gives the time, because the clock of a guest need not agree with the host's. A listing
/// too long for one answer is looked at only as far as that goes.
pub(super) fn remove_beside(guest: &mut dyn GuestFiles, fresh: &GuestPath) -> Result<Sweep, Stop> {
    let (entries, _more) = list(guest, &fresh.parent())?;
    let others: Vec<(String, u64)> = entries
        .into_iter()
        .filter(|entry| entry.kind == FileKind::File)
        .filter_map(|entry| {
            let modified = entry.metadata?.modified;
            let name = String::from_utf8(entry.name).ok()?;
            (is_temporary_name(&name) && name != fresh.file_name()).then_some((name, modified))
        })
        .collect();
    if others.is_empty() {
        return Ok(Sweep {
            removed: 0,
            remaining: false,
        });
    }
    let now = stat(guest, fresh)?.modified;
    let mut removed = 0;
    let mut remaining = false;
    for (name, modified) in others {
        if now.saturating_sub(modified) >= ABANDONED_AFTER && removed < MOST {
            remove(guest, &fresh.sibling(&name), false)?;
            removed += 1;
        } else {
            remaining = true;
        }
    }
    Ok(Sweep { removed, remaining })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn swept_cache_throttles_clean_and_remaining_directories_by_cooldown() {
        let mut cache = SweptCache::default();
        let instance = InstanceId::new("1".repeat(32)).expect("instance");
        let start = Instant::now();

        assert!(cache.should_sweep(&instance, "/workspace", start));

        cache.mark_swept(&instance, "/workspace", true, start);
        assert!(!cache.should_sweep(&instance, "/workspace", start + Duration::from_secs(60)));
        assert!(cache.should_sweep(&instance, "/workspace", start + CLEAN_COOLDOWN));
        assert!(cache.should_sweep(&instance, "/tmp", start + Duration::from_secs(60)));

        cache.mark_swept(&instance, "/tmp", false, start);
        assert!(!cache.should_sweep(&instance, "/tmp", start + Duration::from_secs(10)));
        assert!(cache.should_sweep(&instance, "/tmp", start + RETRY_COOLDOWN));
    }
}
