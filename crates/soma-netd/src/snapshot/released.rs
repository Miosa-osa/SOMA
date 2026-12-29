//! The final counters of released bundles, held until the snapshot has carried them long enough.

use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

use super::Sample;

/// The most released bundles held at once; past it the oldest is given up.
const MAX_HELD: usize = 4096;

/// How far one bundle's final counters have come.
#[derive(Clone, Copy, Eq, PartialEq)]
enum Carried {
    /// In no snapshot yet.
    Never,
    /// In a snapshot that has not been written, or could not be.
    Offered,
    /// In a snapshot a reader could read.
    Written,
}

struct Held {
    sample: Sample,
    at: Instant,
    carried: Carried,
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
            carried: Carried::Never,
        });
    }

    /// The released bundles the snapshot being written at `now` carries, oldest first.
    ///
    /// One that was in a written snapshot and was released more than `retention` ago is dropped;
    /// one that never was is carried however long ago it was released. [`Self::written`] says that
    /// the snapshot reached its file.
    pub(super) fn due(&mut self, now: Instant, retention: Duration) -> Vec<Sample> {
        self.held.retain(|held| {
            held.carried != Carried::Written || now.saturating_duration_since(held.at) <= retention
        });
        self.held
            .iter_mut()
            .map(|held| {
                if held.carried == Carried::Never {
                    held.carried = Carried::Offered;
                }
                held.sample.clone()
            })
            .collect()
    }

    /// Records that the snapshot [`Self::due`] last answered for was written.
    ///
    /// What was released since then was not in it and is left as it is.
    pub(super) fn written(&mut self) {
        for held in &mut self.held {
            if held.carried == Carried::Offered {
                held.carried = Carried::Written;
            }
        }
    }
}
