//! How far the live table can be relied on, and what a line that could not be used costs.
//!
//! The live table is *current* up to the last moment every line since a completed snapshot was
//! known to have been understood in order. Everything here follows from that:
//!
//! - Only a heartbeat or the end of a snapshot moves that moment. The control plane sends a
//!   heartbeat after all it had to say, where a change read from a backlog, or into a snapshot
//!   that is still open, says nothing about the ones behind it.
//! - A lost line puts the table in doubt. The moment then stands still until a full snapshot has
//!   ended, and one is asked for, at most once a minute.
//! - Once a snapshot has begun, only the end of one lets a connection go on by number again.
//! - Creates are refused once the table has not been current for long enough, and at once while a
//!   snapshot asked for over a lost line is awaited.
//! - A revoke whose key can be read is applied at once, whatever else is wrong with its line. A
//!   lost change that may withdraw access does not wait for the minute.
//! - A snapshot replaces the live table whole, or is given up and leaves it alone.

use std::time::{Duration, Instant};

use super::{Entries, FeedViolation, KeyTable, State};
use crate::runner::feed::{FeedEvent, Named};

/// The least time between two full snapshots asked for over a line that may not have mattered. It
/// is also about how long a revoke in such a line may go unnoticed.
const ASK_INTERVAL: Duration = Duration::from_secs(60);

/// How long a snapshot that lost a line has to end, since the line may have been its end. It is
/// longer because a big snapshot that carries a bad line each time must be able to finish.
const OPEN_SNAPSHOT_LIMIT: Duration = Duration::from_mins(5);

/// What the live table stands on. Only the end of a snapshot leads back to `Followed`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Basis {
    /// No snapshot has ended since startup, so a key the table lacks is one not heard of yet.
    Unloaded,
    /// A snapshot was asked for over a lost line: creates are refused until one has ended.
    Resyncing,
    /// A snapshot has begun. What it said may have reached no table, so its lines cannot be
    /// skipped by number, whether it is still being read or was given up.
    Replacing,
    /// A completed snapshot and the lines after it.
    Followed,
}

/// The table a snapshot is building.
#[derive(Debug)]
pub(super) struct Staging {
    pub(super) entries: Entries,
    opened: Instant,
}

impl KeyTable {
    /// Marks a new feed connection. A snapshot the last one left unfinished is given up, and
    /// whenever one is still to come this connection asks for everything (`after=0`).
    pub fn begin_connection(&self) {
        let mut state = self.write();
        if state.awaits_snapshot() {
            state.last_seq = 0;
        }
        // Its lines have reached no table.
        state.doubted |= state.staging.take().is_some();
    }

    /// Whether a full snapshot is still to come, or has begun and not ended.
    #[must_use]
    pub fn awaits_snapshot(&self) -> bool {
        self.read().awaits_snapshot()
    }

    /// Whether a full snapshot was asked for over a lost line and has not ended yet.
    #[must_use]
    pub fn resync_required(&self) -> bool {
        self.read().basis == Basis::Resyncing
    }

    /// Time since the table was last current, or since startup if it never has been.
    #[must_use]
    pub fn feed_age(&self, now: Instant) -> Duration {
        now.saturating_duration_since(self.read().current_at)
    }

    /// Whether the table is too old, or too incomplete, for a sandbox to be started on it.
    #[must_use]
    pub fn refuses_creates(&self, limit: Duration, now: Instant) -> bool {
        let state = self.read();
        matches!(state.basis, Basis::Unloaded | Basis::Resyncing)
            || now.saturating_duration_since(state.current_at) > limit
    }

    /// Takes one feed line, and says whether it was applied or skipped.
    ///
    /// # Errors
    ///
    /// Returns why the connection has to end.
    pub fn take(&self, line: &[u8], now: Instant) -> Result<bool, String> {
        let text = String::from_utf8_lossy(line);
        let mut regressed = false;
        let taken = std::str::from_utf8(line)
            .map_err(|error| error.to_string())
            .and_then(|line| FeedEvent::parse(line).map_err(|error| error.to_string()))
            .and_then(|event| {
                self.apply(&event, now).map_err(|violation| {
                    regressed = matches!(violation, FeedViolation::SequenceRegressed { .. });
                    format!("{violation:?}")
                })
            });
        let mut state = self.write();
        let urgent = taken.as_ref().is_err_and(|reason| {
            eprintln!("soma-api: runner feed: a line could not be used: {reason}: {text}");
            state.lose(&Named::of(&text), regressed)
        });
        // Asked after every line, so that a snapshot which had to wait needs no second bad one.
        if urgent || state.ask_is_due(now) {
            return Err(state.ask(now));
        }
        match taken {
            Err(reason) if regressed => Err(reason),
            taken => Ok(taken.is_ok()),
        }
    }

    /// Accounts for a line that runs on without an end, and says why the connection ends.
    pub fn overrun(&self, now: Instant) -> String {
        let mut state = self.write();
        state.doubted = true;
        if state.ask_is_due(now) {
            return state.ask(now);
        }
        "a feed line exceeded the line limit".to_owned()
    }
}

impl State {
    pub(super) fn open_snapshot(&mut self, now: Instant) {
        self.staging = Some(Staging {
            entries: Entries::default(),
            opened: now,
        });
        // Its end replaces whatever was lost before it, and until then the table is not current.
        self.doubted = false;
        self.need_snapshot();
    }

    pub(super) fn replace_live(&mut self, staged: Staging) {
        self.live = staged.entries;
        // What the control plane changed since may still be on its way.
        self.current_at = staged.opened;
        self.basis = Basis::Followed;
        self.doubted = false;
        self.forget_unlisted_scopes();
    }

    /// The control plane has nothing more to say: the table is current unless a line is missing.
    pub(super) fn caught_up(&mut self, now: Instant) {
        if !self.doubted && !self.awaits_snapshot() {
            self.current_at = now;
        }
    }

    fn awaits_snapshot(&self) -> bool {
        self.basis != Basis::Followed
    }

    /// Going on by number is over until a snapshot has ended.
    fn need_snapshot(&mut self) {
        if self.basis == Basis::Followed {
            self.basis = Basis::Replacing;
        }
    }

    /// Records a line that could not be used. Returns whether it may leave withdrawn access in
    /// force, which cannot wait.
    fn lose(&mut self, named: &Named, regressed: bool) -> bool {
        // Counted, so that the next connection does not meet the line again.
        self.last_seq = self.last_seq.max(named.seq.unwrap_or(0));
        match (named.kind.as_deref(), &mut self.staging) {
            (Some("key_revoke"), _) => {
                let Some(hash) = &named.key_hash else {
                    return true;
                };
                self.revoke_key(hash);
                self.doubted = true;
            }
            (Some("key_upsert" | "tenant_policy"), None) => return true,
            // Left out of the table being built, which refuses what it lacks.
            (Some("key_upsert"), Some(staging)) => match &named.key_hash {
                Some(hash) => drop(staging.entries.keys.remove(hash)),
                None => self.doubted = true,
            },
            (Some("tenant_policy"), Some(staging)) => match &named.tenant_id {
                Some(tenant_id) => staging.entries.withhold_tenant(tenant_id),
                None => self.doubted = true,
            },
            // What was staged is part of one snapshot and part of another, or already over.
            (Some("snapshot_begin" | "snapshot_end"), _) => {
                self.doubted = true;
                self.staging = None;
                self.need_snapshot();
            }
            // A heartbeat, or a kind this runner does not know, withdraws nothing. One numbered
            // backwards still shows that the numbering is not the one this table follows.
            (Some(_), _) => self.doubted |= regressed,
            (None, _) => self.doubted = true,
        }
        false
    }

    /// Whether to ask for a full snapshot now over what was lost. One that is still to come, or
    /// is under way, is given its time first: a line that is part of every one would otherwise
    /// keep it from ever being read.
    fn ask_is_due(&self, now: Instant) -> bool {
        let (since, wait) = match &self.staging {
            Some(staging) => (Some(staging.opened), OPEN_SNAPSHOT_LIMIT),
            // The first connection asks for everything, so startup counts as asking.
            None => (
                self.asked
                    .or((self.basis == Basis::Unloaded).then_some(self.current_at)),
                ASK_INTERVAL,
            ),
        };
        self.doubted && since.is_none_or(|since| now.saturating_duration_since(since) >= wait)
    }

    /// Asks for a full snapshot: the next connection starts from `after=0`, and creates are
    /// refused until the snapshot has ended. Returns why this connection ends.
    fn ask(&mut self, now: Instant) -> String {
        self.staging = None;
        self.last_seq = 0;
        self.doubted = false;
        if self.basis != Basis::Unloaded {
            self.basis = Basis::Resyncing;
        }
        self.asked = Some(now);
        "a line was lost; resyncing from after=0, creates refused until the snapshot ends"
            .to_owned()
    }
}

#[cfg(test)]
#[path = "key_follow_model_tests.rs"]
mod model_tests;
#[cfg(test)]
#[path = "key_follow_tests.rs"]
mod tests;
