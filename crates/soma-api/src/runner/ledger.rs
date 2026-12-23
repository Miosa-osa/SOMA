//! The lifetimes this runner owes its sandboxes, kept on disk so a restart does not forget them.
//!
//! The engine's state store keeps a sandbox and its tenant label across a restart, but not when
//! the sandbox was created or when it must end. Without those a restarted runner could only give
//! every sandbox a fresh default lifetime, which drops the tenant's hard cap and resurrects an
//! idle timeout the caller had turned off. Each sandbox therefore has one small file here,
//! written when its record is made or its timeout changes and removed when it ends.
//!
//! Deadlines are kept as wall-clock times, because a monotonic instant means nothing to the next
//! process. A file is not synced to disk: a restart of this process keeps the page cache, and a
//! host that loses power loses the sandboxes the files describe. A file that is missing or does
//! not parse is treated as no record at all, and the sandbox is recovered as one the runner
//! knows nothing about ([`Sandboxes::recover`](super::sandboxes::Sandboxes::recover)).

use std::{
    fs, io,
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};

use crate::runner::{idle::Clock, ids::SandboxId, owner::Owner};

/// The directory, inside the journal's, that holds one file per sandbox.
const DIRECTORY: &str = "lifetimes";
/// No entry is anywhere near this long; a longer file is not one this runner wrote.
const MAX_ENTRY_BYTES: u64 = 4_096;

/// Where the lifetimes are kept.
#[derive(Debug)]
pub struct Ledger {
    directory: PathBuf,
}

/// One sandbox's entry.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Saved {
    pub tenant_id: String,
    pub key_id: Option<String>,
    pub project_id: Option<String>,
    created_unix_ms: u64,
    idle_s: Option<u64>,
    hard_deadline_unix_ms: Option<u64>,
    tenant_deadline_unix_ms: Option<u64>,
    /// The sandbox was recovered with no entry and its tenant's lifetime cap has not been applied
    /// yet. It is kept here so a second restart, before the cap was known, still owes it. An
    /// entry written before this field existed never owed one.
    #[serde(default)]
    pub cap_pending: bool,
}

/// One moment on both clocks, which is what turns an instant into a wall-clock time and back.
#[derive(Clone, Copy, Debug)]
pub struct Moment {
    pub instant: Instant,
    pub wall: SystemTime,
}

impl Moment {
    #[must_use]
    pub fn now() -> Self {
        Self {
            instant: Instant::now(),
            wall: SystemTime::now(),
        }
    }

    fn unix_ms(self, instant: Instant) -> u64 {
        let wall = if instant >= self.instant {
            self.wall.checked_add(instant - self.instant)
        } else {
            self.wall.checked_sub(self.instant - instant)
        };
        wall.and_then(|wall| wall.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |since| {
                u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
            })
    }

    /// The instant of a recorded wall-clock time. One this process cannot represent is read as
    /// now, which ends a deadline at once rather than never.
    fn instant(self, unix_ms: u64) -> Instant {
        let Some(wall) = UNIX_EPOCH.checked_add(Duration::from_millis(unix_ms)) else {
            return self.instant;
        };
        match wall.duration_since(self.wall) {
            Ok(ahead) => self.instant.checked_add(ahead),
            Err(behind) => self.instant.checked_sub(behind.duration()),
        }
        .unwrap_or(self.instant)
    }
}

impl Saved {
    #[must_use]
    pub fn of(owner: &Owner, clock: &Clock, cap_pending: bool, now: Moment) -> Self {
        let (idle, hard, tenant) = clock.limits();
        Self {
            tenant_id: owner.tenant_id.clone(),
            key_id: owner.key_id.clone(),
            project_id: owner.project_id.clone(),
            created_unix_ms: now.unix_ms(owner.created),
            idle_s: idle.map(|idle| idle.as_secs()),
            hard_deadline_unix_ms: hard.map(|deadline| now.unix_ms(deadline)),
            tenant_deadline_unix_ms: tenant.map(|deadline| now.unix_ms(deadline)),
            cap_pending,
        }
    }

    /// When the sandbox was created and the clock it is owed, in this process's instants.
    #[must_use]
    pub fn resume(&self, now: Moment) -> (Instant, Clock) {
        let clock = Clock::resume(
            self.idle_s.map(Duration::from_secs),
            now.instant,
            self.hard_deadline_unix_ms.map(|at| now.instant(at)),
            self.tenant_deadline_unix_ms.map(|at| now.instant(at)),
        );
        (now.instant(self.created_unix_ms).min(now.instant), clock)
    }
}

impl Ledger {
    /// Opens the ledger beside the journal in `journal_directory`.
    ///
    /// # Errors
    ///
    /// Returns the failure to create its directory.
    pub fn open(journal_directory: &Path) -> io::Result<Self> {
        let directory = journal_directory.join(DIRECTORY);
        fs::create_dir_all(&directory)?;
        Ok(Self { directory })
    }

    fn path(&self, id: &SandboxId) -> PathBuf {
        self.directory.join(format!("{}.json", id.as_str()))
    }

    /// Writes one sandbox's entry, replacing the one it had.
    ///
    /// A failure is logged and otherwise ignored: the sandbox is served either way, and one
    /// whose entry is missing is recovered as an unrecorded one.
    pub fn save(&self, id: &SandboxId, saved: &Saved) {
        let path = self.path(id);
        let staged = path.with_extension("tmp");
        let written = serde_json::to_vec(saved)
            .map_err(io::Error::other)
            .and_then(|bytes| fs::write(&staged, bytes))
            .and_then(|()| fs::rename(&staged, &path));
        if let Err(error) = written {
            eprintln!("soma-api: runner could not record the lifetime of {id}: {error}");
        }
    }

    /// The entry of one sandbox, if there is a readable one.
    #[must_use]
    pub fn load(&self, id: &SandboxId) -> Option<Saved> {
        let path = self.path(id);
        if fs::metadata(&path).ok()?.len() > MAX_ENTRY_BYTES {
            return None;
        }
        serde_json::from_slice(&fs::read(path).ok()?).ok()
    }

    pub fn forget(&self, id: &SandboxId) {
        let _gone = fs::remove_file(self.path(id));
    }

    /// Removes every entry whose sandbox `known` does not name, so entries of sandboxes that
    /// ended while this runner was not running do not accumulate.
    pub fn prune(&self, known: impl Fn(&SandboxId) -> bool) {
        let Ok(entries) = fs::read_dir(&self.directory) else {
            return;
        };
        for path in entries.flatten().map(|entry| entry.path()) {
            let id = path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .and_then(SandboxId::parse);
            if !id.is_some_and(|id| known(&id)) {
                let _gone = fs::remove_file(path);
            }
        }
    }
}
