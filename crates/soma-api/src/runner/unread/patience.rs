//! How long a streamed answer waits for its reader before it is given up.

use std::{
    sync::{Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use tokio::time::Instant;

/// The bytes a reader must take to have its whole limit again: the largest single transfer.
pub(super) const PIECE: usize = soma::MAX_FILE_BYTES;

/// What a reader has left of the time it may keep its answer waiting.
///
/// Waiting uses it up, and every byte the reader takes gives back that byte's part of it, so what
/// a reader is held to is a pace: the whole of it for each [`PIECE`]. It does not matter in what
/// lengths the bytes went, nor how many of them were ahead of the one that is waited for.
#[derive(Debug)]
pub(super) struct Patience {
    whole: Duration,
    left: Mutex<Left>,
}

#[derive(Debug)]
struct Left {
    time: Duration,
    /// Set while the reader is waited for, to where `time` has been charged up to.
    since: Option<Instant>,
}

impl Left {
    fn charge(&mut self) {
        if let Some(since) = &mut self.since {
            let now = Instant::now();
            self.time = self.time.saturating_sub(now.duration_since(*since));
            *since = now;
        }
    }
}

impl Patience {
    pub(super) const fn new(whole: Duration) -> Self {
        Self {
            whole,
            left: Mutex::new(Left {
                time: whole,
                since: None,
            }),
        }
    }

    fn left(&self) -> MutexGuard<'_, Left> {
        let mut left = self.left.lock().unwrap_or_else(PoisonError::into_inner);
        left.charge();
        left
    }

    /// The reader has taken `bytes`.
    pub(super) fn restore(&self, bytes: usize) {
        let part = |bytes: usize| u32::try_from(bytes).unwrap_or(u32::MAX);
        let mut left = self.left();
        let earned = self.whole * part(bytes.min(PIECE).div_ceil(1024)) / part(PIECE / 1024);
        left.time = (left.time + earned).min(self.whole);
    }

    /// Waits for `wait`, or answers `None` once nothing is left. One wait at a time.
    pub(super) async fn spend<T>(&self, wait: impl Future<Output = T>) -> Option<T> {
        tokio::pin!(wait);
        self.left().since = Some(Instant::now());
        loop {
            let left = self.left().time;
            let waited = tokio::time::timeout(left, wait.as_mut()).await.ok();
            let mut left = self.left();
            // What was taken meanwhile has given time back.
            if waited.is_some() || left.time.is_zero() {
                left.since = None;
                return waited;
            }
        }
    }
}
