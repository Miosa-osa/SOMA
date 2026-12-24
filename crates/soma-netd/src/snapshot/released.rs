//! The final counters of released bundles, held until the snapshot has carried them long enough.

use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

use super::Sample;

/// The most released bundles held at once; past it the oldest is given up.
const MAX_HELD: usize = 4096;

struct Held {
    sample: Sample,
    at: Instant,
    written: bool,
}

/// What was released and not yet carried for the whole retention.
pub(super) struct Released {
    on: bool,
    held: VecDeque<Held>,
}

impl Released {
    /// Nothing held and nothing kept, which is how the daemon starts.
    pub(super) const fn off() -> Self {
        Self {
            on: false,
            held: VecDeque::new(),
        }
    }

    /// Starts keeping what is released: a snapshot is being written.
    pub(super) const fn turn_on(&mut self) {
        self.on = true;
    }

    /// Keeps one released bundle's final counters.
    pub(super) fn push(&mut self, sample: Sample, at: Instant) {
        if !self.on {
            return;
        }
        if self.held.len() >= MAX_HELD {
            self.held.pop_front();
        }
        self.held.push_back(Held {
            sample,
            at,
            written: false,
        });
    }

    /// The released bundles the snapshot being written at `now` carries, oldest first.
    ///
    /// One that has been carried before and was released more than `retention` ago is dropped;
    /// one never carried is carried however long ago it was released.
    pub(super) fn due(&mut self, now: Instant, retention: Duration) -> Vec<Sample> {
        self.held
            .retain(|held| !held.written || now.saturating_duration_since(held.at) <= retention);
        self.held
            .iter_mut()
            .map(|held| {
                held.written = true;
                held.sample.clone()
            })
            .collect()
    }
}
