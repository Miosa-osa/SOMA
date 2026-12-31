//! When the refill may try one shape again.

use std::time::{Duration, Instant};

/// The first retry of a shape that failed; each further failure doubles it.
const FIRST_RETRY: Duration = Duration::from_secs(5);
/// The longest a failing shape waits between attempts.
const LONGEST_RETRY: Duration = Duration::from_secs(60);
/// How long nothing of a shape may fail after its last build before its failures are forgotten.
const SETTLED: Duration = LONGEST_RETRY;

/// The backoff of one shape.
///
/// A build that failed and a prepared machine that died are the same failure here. On a host
/// short of memory one build can get the machine before it killed, so a build that succeeds is no
/// proof that the shape can be kept, and does not reset the wait.
#[derive(Clone, Copy, Default)]
pub(super) struct Pace {
    /// Failures with no settled time between them, which sets how long the next attempt waits.
    failures: u32,
    /// Nothing is built before this moment.
    retry_at: Option<Instant>,
    /// When the last build succeeded, if nothing has failed since.
    built_at: Option<Instant>,
}

impl Pace {
    /// The moment to wait for, while there is one.
    pub(super) fn waits_until(&self, now: Instant) -> Option<Instant> {
        self.retry_at.filter(|at| *at > now)
    }

    /// Whether this shape has unforgotten failures, so only one worker probes it at a time.
    pub(super) fn is_failing(&self, now: Instant) -> bool {
        self.failures > 0
            && self
                .built_at
                .is_none_or(|built| now.saturating_duration_since(built) < SETTLED)
    }

    pub(super) fn built(&mut self, now: Instant) {
        self.built_at = Some(now);
    }

    /// Several failures found while a wait already runs are one: they share its cause.
    pub(super) fn failed(&mut self, now: Instant) {
        if self.waits_until(now).is_some() {
            return;
        }
        if (self.built_at.take())
            .is_some_and(|built| now.saturating_duration_since(built) >= SETTLED)
        {
            self.failures = 0;
        }
        let doublings = self.failures.min(6);
        self.failures = self.failures.saturating_add(1);
        self.retry_at = Some(now + (FIRST_RETRY * (1 << doublings)).min(LONGEST_RETRY));
    }

    /// Ends the wait, as the passing of time would.
    #[cfg(test)]
    pub(super) fn elapse(&mut self) {
        self.retry_at = Some(Instant::now());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_build_that_was_followed_by_quiet_forgets_the_failures() {
        let mut pace = Pace::default();
        let mut now = Instant::now();
        // Every build succeeds and its machine dies at the next look.
        for wait in [5, 10, 20, 40, 60, 60] {
            pace.built(now);
            pace.failed(now);
            pace.failed(now + Duration::from_secs(1));
            let until = now + Duration::from_secs(wait);
            assert_eq!(pace.waits_until(now), Some(until));
            assert_eq!(pace.waits_until(until), None);
            now = until;
        }
        pace.built(now);
        now += SETTLED;
        pace.failed(now);
        assert_eq!(pace.waits_until(now), Some(now + FIRST_RETRY));
    }
}
