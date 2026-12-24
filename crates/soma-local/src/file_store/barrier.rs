//! Group commit for the state store's durable writes.
//!
//! A create makes two durable writes (`Engine::launch_machine`'s write-ahead
//! intent and its post-ready publication), and each write is a sync of the
//! record's bytes and a sync of the link that publishes them. On a disk-backed
//! state root that is four syncs per create, and they serialize: the disk
//! commits one at a time, so the cost grows with concurrency instead of staying
//! flat. Measured on host-04 with the state root on disk, the two writes were
//! 8.1 ms of an 11.3 ms create at c=1 and 33.2 ms of 40.8 ms at c=33, with the
//! p90 of the first write reaching 40 ms.
//!
//! One barrier serves every writer on a state root. A writer calls
//! [`SyncBarrier::commit`] once its bytes are written and once its link is
//! published; the first writer to arrive performs the sync for every writer
//! that arrived with it, and the rest are released by that one call. On Linux
//! the sync is `syncfs`, which commits everything already dirty on the
//! filesystem, so a single call covers the whole batch. A target without a
//! filesystem-wide sync does not use the barrier: every writer there syncs its
//! own files.
//!
//! The guarantee is the one the store already had, and it is why there is no
//! loss window: `commit` returns only after a sync that provably covers the
//! caller's own write. A writer joins the open round when it arrives. The leader
//! closes the round and only then starts the sync, so the sync covers every
//! writer of that round, and its outcome is the round's outcome for good: no
//! later sync can replace it for a writer that has not woken yet. A writer that
//! arrives while a sync is running joins the next round rather than being
//! released by a sync that may have started before its write.
//!
//! A failed sync also fails the round that opened while it ran. It may have
//! tried to write those writers' data, and the kernel reports a writeback error
//! once, so the sync that follows can succeed without that data on the disk. A
//! writer that arrives only after the failure is not told of it.
//!
//! Nobody else is obliged to run that next sync, so a writer that needs it
//! leads it: when the sync in flight ends and a waiting writer's round has no
//! outcome, the writer takes the leadership itself (issue #118). Before that,
//! such a writer waited for some later writer to arrive and lead, and on a root
//! where none did it waited forever.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex, OnceLock, PoisonError},
    time::Duration,
};

use soma::StateStoreFailure;

/// How long the leader of a batch lets other writers join it before it syncs.
///
/// The cost is paid once per batch and is bounded well below the disk sync it
/// replaces, so on a disk-backed root it is a few percent of the call. It is
/// what makes concurrent writers share a sync instead of each paying their own;
/// without it a writer that arrives while the leader already holds the
/// leadership would wait for the following sync, and a busy root would pay one
/// sync per writer again.
const BATCH_WINDOW: Duration = Duration::from_micros(200);

/// One barrier per state root, shared by every store opened on that root.
///
/// The store is opened once per facade and a runner holds a pool of facades in
/// one process, so a barrier owned by a single store would never see two
/// writers at once. This registry is what makes a batch a batch. The entry
/// lives for the process; a state root is a deployment constant, so the map
/// holds one entry per root in practice.
static BARRIERS: Mutex<BTreeMap<PathBuf, Arc<SyncBarrier>>> = Mutex::new(BTreeMap::new());

/// Returns the barrier for `root`, creating it on first use.
pub(super) fn for_root(root: &Path) -> Arc<SyncBarrier> {
    let mut barriers = BARRIERS.lock().unwrap_or_else(PoisonError::into_inner);
    Arc::clone(
        barriers
            .entry(root.to_path_buf())
            .or_insert_with(|| Arc::new(SyncBarrier::new(BATCH_WINDOW))),
    )
}

/// What the sync of one round reported to every writer of that round, once it has ended.
type Round = Arc<OnceLock<Result<(), StateStoreFailure>>>;

/// The writers of one state root, in rounds that each share a sync.
pub(super) struct SyncBarrier {
    rounds: Mutex<Rounds>,
    released: Condvar,
    window: Duration,
}

#[derive(Default)]
struct Rounds {
    /// The round a writer that arrives now joins. No sync has started for it.
    open: Round,
    /// One writer performs a sync; every other writer waits for it.
    syncing: bool,
}

impl SyncBarrier {
    pub(super) fn new(window: Duration) -> Self {
        Self {
            rounds: Mutex::new(Rounds::default()),
            released: Condvar::new(),
            window,
        }
    }

    /// Runs `sync` once for this writer and for every writer that joined it, and
    /// returns only once this writer's own write is durable.
    ///
    /// # Errors
    ///
    /// Returns the failure the sync reported. A writer that waited for another
    /// writer's sync receives that sync's failure rather than a success it
    /// cannot vouch for.
    pub(super) fn commit(
        &self,
        sync: impl FnOnce() -> Result<(), StateStoreFailure>,
    ) -> Result<(), StateStoreFailure> {
        let mut rounds = self.rounds.lock().unwrap_or_else(PoisonError::into_inner);
        let mine = Arc::clone(&rounds.open);
        while rounds.syncing {
            rounds = self
                .released
                .wait(rounds)
                .unwrap_or_else(PoisonError::into_inner);
            if let Some(outcome) = mine.get() {
                return *outcome;
            }
        }
        // Nobody syncs and this round has no outcome, so it is still the open one.
        rounds.syncing = true;
        drop(rounds);

        // Writers already blocked on the mutex join this round; anyone slower
        // than the window joins the next one instead of being released by a sync
        // that may have started before its write.
        std::thread::sleep(self.window);
        let mut rounds = self.rounds.lock().unwrap_or_else(PoisonError::into_inner);
        rounds.open = Round::default();
        drop(rounds);

        let result = sync();

        let mut rounds = self.rounds.lock().unwrap_or_else(PoisonError::into_inner);
        let _ = mine.set(result);
        if result.is_err() {
            let _ = std::mem::take(&mut rounds.open).set(result);
        }
        rounds.syncing = false;
        drop(rounds);
        self.released.notify_all();
        result
    }
}

#[cfg(test)]
#[path = "barrier_tests.rs"]
mod tests;
