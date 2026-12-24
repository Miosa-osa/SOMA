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
//! [`SyncBarrier::begin`] before it writes anything, and [`Write::commit`] once
//! its bytes are written and again once its link is published. The first writer
//! to commit performs the sync for every writer that committed with it, and the
//! rest are released by that one call. On Linux the sync is `syncfs`, which
//! commits everything already dirty on the filesystem, so a single call covers
//! the whole batch. A target without a filesystem-wide sync does not use the
//! barrier: every writer there syncs its own files.
//!
//! The syncs of a barrier run one at a time and are counted, and `commit`
//! returns success under two rules about that count:
//!
//! - A sync that started after `commit` was called has succeeded. One already
//!   running may have started before the caller's last write, so its success
//!   says nothing about that write.
//! - No sync that ended after `begin` has failed. Such a sync may have tried to
//!   write the caller's data, and the kernel reports a writeback error once, so
//!   the sync that follows can succeed without that data on the disk. This
//!   holds whether the caller had committed by the time the sync failed or was
//!   still writing.
//!
//! The count covers the syncs of one process. A writeback error that another
//! process's sync of the same filesystem was the first to be told of is not
//! seen here (ADR 0108).
//!
//! Nobody else is obliged to run the sync a writer needs, so a writer that
//! finds none running leads it itself (issue #118). Before that, such a writer
//! waited for some later writer to arrive and lead, and on a root where none
//! did it waited forever.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError},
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

/// The syncs of one state root, each shared by the writers that wait for it.
pub(super) struct SyncBarrier {
    syncs: Mutex<Syncs>,
    ended: Condvar,
    window: Duration,
}

/// The syncs of one barrier, numbered from one in the order they ran.
#[derive(Default)]
struct Syncs {
    /// The number of the last sync that started.
    started: u64,
    /// The number of the last sync that ended.
    ended: u64,
    /// The number of the last sync that failed, and what it reported.
    failed: Option<(u64, StateStoreFailure)>,
    /// A writer leads: it runs a sync, or is about to.
    led: bool,
}

impl SyncBarrier {
    pub(super) fn new(window: Duration) -> Self {
        Self {
            syncs: Mutex::new(Syncs::default()),
            ended: Condvar::new(),
            window,
        }
    }

    /// Begins one durable write. Call it before anything is written: a sync that fails from
    /// here on fails this write.
    pub(super) fn begin(&self) -> Write<'_> {
        Write {
            barrier: self,
            began_after: self.lock().ended,
        }
    }

    fn lock(&self) -> MutexGuard<'_, Syncs> {
        self.syncs.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Lets other writers join, then runs `sync` for all of them.
    fn lead(&self, sync: impl FnOnce() -> Result<(), StateStoreFailure>) {
        std::thread::sleep(self.window);
        let number = {
            let mut syncs = self.lock();
            syncs.started += 1;
            syncs.started
        };
        let result = sync();
        let mut syncs = self.lock();
        syncs.ended = number;
        if let Err(failure) = result {
            syncs.failed = Some((number, failure));
        }
        syncs.led = false;
        drop(syncs);
        self.ended.notify_all();
    }
}

/// One writer's durable write, from before its first byte until it is durable.
pub(super) struct Write<'a> {
    barrier: &'a SyncBarrier,
    /// The number of the last sync that had ended when this write began.
    began_after: u64,
}

impl Write<'_> {
    /// Returns once everything this writer has written so far is durable, running `sync` for
    /// itself and every writer that waits with it, or waiting for a writer that does.
    ///
    /// # Errors
    ///
    /// Returns the failure of a sync that ended since the write began, whoever ran it and
    /// whatever a later one reported.
    pub(super) fn commit(
        &self,
        sync: impl FnOnce() -> Result<(), StateStoreFailure>,
    ) -> Result<(), StateStoreFailure> {
        let mut sync = Some(sync);
        let mut syncs = self.barrier.lock();
        // Counted as started only as it starts, so a sync still being gathered is this one.
        let needed = syncs.started + 1;
        loop {
            if let Some((number, failure)) = syncs.failed
                && number > self.began_after
            {
                return Err(failure);
            }
            if syncs.ended >= needed {
                return Ok(());
            }
            if !syncs.led
                && let Some(sync) = sync.take()
            {
                syncs.led = true;
                drop(syncs);
                self.barrier.lead(sync);
                syncs = self.barrier.lock();
            } else {
                syncs = self
                    .barrier
                    .ended
                    .wait(syncs)
                    .unwrap_or_else(PoisonError::into_inner);
            }
        }
    }
}

#[cfg(test)]
#[path = "barrier_tests.rs"]
mod tests;
