//! What a create puts on record, and what it does to a record that is there already.

use std::{hash::Hash, sync::atomic::Ordering, time::Instant};

use soma::OperationId;

use super::{Entry, Windows};

impl<K: Clone + Eq + Hash> Windows<K> {
    /// Records the network a sandbox was created with, when the create named one.
    ///
    /// A window already recorded for the identity is kept: a create replayed for a sandbox that
    /// is up must not lose the window the service still has to close.
    pub fn created(&self, id: &K, base: &'static str, windowed: bool) {
        let mut windows = self.lock();
        let entry = windows.entry(id.clone()).or_default();
        entry.base = Some(base);
        entry.windowed = windowed;
        entry.creation = Some(self.creations.fetch_add(1, Ordering::Relaxed));
    }

    /// Records the create `launch` of a sandbox whose identity can be used again, with the
    /// network it named, if any.
    ///
    /// The same operation is a replay, and keeps the window as [`Self::created`] does. Another
    /// one launched a new machine in place of one that was lost, so what the entry says is of
    /// the machine that is gone. A window on record is then due now and not dropped: an open can
    /// have reached the new machine before this is called, and the deny that ends the record
    /// closes that one too. An entry of an unknown launch is kept as a replay would keep it.
    pub fn launched(&self, id: &K, launch: &OperationId, network: Option<(&'static str, bool)>) {
        let mut windows = self.lock();
        if network.is_none() && !windows.contains_key(id) {
            return;
        }
        let entry = windows.entry(id.clone()).or_default();
        let replaced = entry.launch.as_ref().is_some_and(|known| known != launch);
        if replaced {
            entry.replaced();
        }
        if let Some((base, windowed)) = network {
            entry.base = Some(base);
            entry.windowed = windowed;
        }
        if replaced || network.is_some() {
            entry.creation = Some(self.creations.fetch_add(1, Ordering::Relaxed));
        }
        entry.launch = Some(launch.clone());
    }

    /// Records the restore `launch` of a sandbox, whose machine has no window open whatever is on
    /// record.
    ///
    /// A restore is admitted only for the shape the sandbox was launched with, so the network a
    /// create named is the restored machine's too. A windowed one is the exception: a restored
    /// machine is not known to hold a bundle, and what it can open is its host's to answer.
    ///
    /// As [`Self::launched`], except that an entry of an unknown launch, which is one from before
    /// this service started or of a fork, is of the machine that is gone. Were this a replay
    /// after all, a window opened since is closed early, and its owner can open it again. Kept
    /// for a machine that is gone, it would be answered as open on one that is denied.
    pub fn restored(&self, id: &K, launch: &OperationId) {
        let mut windows = self.lock();
        if let Some(entry) = windows.get_mut(id)
            && entry.launch.as_ref() != Some(launch)
        {
            let base = entry.base.filter(|_| !entry.windowed);
            entry.replaced();
            entry.base = base;
            entry.creation = Some(self.creations.fetch_add(1, Ordering::Relaxed));
            entry.launch = Some(launch.clone());
        }
    }
}

impl Entry {
    /// Leaves nothing of the machine that is gone, except a window that is due now.
    fn replaced(&mut self) {
        self.base = None;
        self.windowed = false;
        if let Some(window) = self.window.as_mut() {
            window.expires = Instant::now();
        }
    }
}
