//! A sandbox's idle timeout and lifetime cap (contract C7).

use std::time::{Duration, Instant};

/// The idle timeout when neither the request nor the tenant names one.
pub const DEFAULT_IDLE_TIMEOUT_SECONDS: u64 = 300;
/// The longest idle timeout a request may ask for.
pub const MAX_IDLE_TIMEOUT_SECONDS: u64 = 86_400;

/// How long a sandbox may live: an idle timeout every authenticated call resets, a hard lifetime
/// cap from creation that polling does not extend, and an immutable tenant maximum lifetime.
/// `None` means no limit of that kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Lifetime {
    pub idle: Option<Duration>,
    pub max: Option<Duration>,
    pub tenant_max: Option<Duration>,
}

impl Lifetime {
    /// `idle_seconds` of 0 is no idle timeout (C7); the cap still applies.
    #[must_use]
    pub fn from_seconds(idle_seconds: u64, max_seconds: Option<u64>) -> Self {
        let cap = max_seconds.map(Duration::from_secs);
        Self {
            idle: (idle_seconds > 0).then(|| Duration::from_secs(idle_seconds)),
            max: cap,
            tenant_max: cap,
        }
    }

    /// Builds a create lifetime where `timeout_seconds` is a hard wall-clock deadline capped by
    /// `tenant_max_lifetime_seconds` (never reset by `GET` or `exec`), and `idle_timeout_seconds`
    /// is the optional inactivity timer.
    #[must_use]
    pub fn for_create(
        timeout_seconds: u64,
        idle_timeout_seconds: Option<u64>,
        tenant_max_lifetime_seconds: Option<u64>,
    ) -> Self {
        let idle = idle_timeout_seconds
            .and_then(|seconds| (seconds > 0).then(|| Duration::from_secs(seconds)));
        let request_max = (timeout_seconds > 0).then(|| Duration::from_secs(timeout_seconds));
        let tenant_max = tenant_max_lifetime_seconds.map(Duration::from_secs);
        let max = match (request_max, tenant_max) {
            (Some(req), Some(cap)) => Some(req.min(cap)),
            (req, cap) => req.or(cap),
        };
        Self {
            idle,
            max,
            tenant_max,
        }
    }
}

/// One sandbox's running clock.
#[derive(Clone, Copy, Debug)]
pub struct Clock {
    idle: Option<Duration>,
    last_activity: Instant,
    hard_deadline: Option<Instant>,
    tenant_hard_deadline: Option<Instant>,
}

impl Clock {
    #[must_use]
    pub fn start(lifetime: Lifetime, created: Instant) -> Self {
        Self {
            idle: lifetime.idle,
            last_activity: created,
            // A lifetime too long to be a moment on this clock is one that never ends.
            hard_deadline: lifetime.max.and_then(|max| created.checked_add(max)),
            tenant_hard_deadline: lifetime.tenant_max.and_then(|max| created.checked_add(max)),
        }
    }

    /// A clock picked up again after a restart: the idle timeout starts over at `now`, and the
    /// hard deadlines are the ones the sandbox was given, however close or far past they are.
    #[must_use]
    pub const fn resume(
        idle: Option<Duration>,
        now: Instant,
        hard_deadline: Option<Instant>,
        tenant_hard_deadline: Option<Instant>,
    ) -> Self {
        Self {
            idle,
            last_activity: now,
            hard_deadline,
            tenant_hard_deadline,
        }
    }

    /// The idle timeout, the request's hard deadline and the tenant's, for keeping across a
    /// restart.
    #[must_use]
    pub const fn limits(&self) -> (Option<Duration>, Option<Instant>, Option<Instant>) {
        (self.idle, self.hard_deadline, self.tenant_hard_deadline)
    }

    /// Gives a sandbox that has no tenant deadline one, when its tenant's cap becomes known.
    pub const fn cap(&mut self, tenant_hard_deadline: Instant) {
        if self.tenant_hard_deadline.is_none() {
            self.tenant_hard_deadline = Some(tenant_hard_deadline);
        }
    }

    /// Sets the hard deadline to `now`, whatever it was.
    pub const fn fall_due(&mut self, now: Instant) {
        self.hard_deadline = Some(now);
    }

    /// Whether a deadline no activity can move has passed: the sandbox ends whoever is still
    /// using it.
    #[must_use]
    pub fn hard_expired(&self, now: Instant) -> bool {
        [self.hard_deadline, self.tenant_hard_deadline]
            .into_iter()
            .flatten()
            .any(|deadline| deadline <= now)
    }

    /// Resets the idle timer: called for every authenticated call on the sandbox.
    /// Never extends the hard lifetime deadline.
    pub fn touch(&mut self, now: Instant) {
        self.last_activity = self.last_activity.max(now);
    }

    /// Replaces the sandbox timeout (`PATCH {"timeout": N}`), capped by the tenant ceiling.
    /// Passing `None` (`timeout: 0`) clears the request timeout and idle timer while preserving
    /// any tenant `max_lifetime_seconds` cap.
    pub fn extend(&mut self, timeout: Option<Duration>, now: Instant) {
        self.hard_deadline = timeout.and_then(|duration| now.checked_add(duration));
        if timeout.is_none() {
            self.idle = None;
        }
        self.touch(now);
    }

    /// When the sandbox ends unless extended, or `None` if nothing will end it.
    #[must_use]
    pub fn deadline(&self) -> Option<Instant> {
        let idle = self
            .idle
            .and_then(|idle| self.last_activity.checked_add(idle));
        let earliest = |a: Option<Instant>, b: Option<Instant>| match (a, b) {
            (Some(x), Some(y)) => Some(x.min(y)),
            (x, y) => x.or(y),
        };
        earliest(
            earliest(idle, self.hard_deadline),
            self.tenant_hard_deadline,
        )
    }

    #[must_use]
    pub fn expired(&self, now: Instant) -> bool {
        self.deadline().is_some_and(|deadline| deadline <= now)
    }

    #[must_use]
    pub fn idle_seconds(&self) -> u64 {
        self.idle.map_or(0, |idle| idle.as_secs())
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::{Clock, Lifetime};

    #[test]
    fn activity_pushes_the_idle_deadline_but_not_the_cap() {
        let start = Instant::now();
        let mut clock = Clock::start(Lifetime::from_seconds(10, Some(25)), start);

        assert!(!clock.expired(start + Duration::from_secs(9)));
        assert!(clock.expired(start + Duration::from_secs(10)));
        clock.touch(start + Duration::from_secs(9));
        assert!(!clock.expired(start + Duration::from_secs(18)));
        clock.touch(start + Duration::from_secs(18));
        assert!(
            clock.expired(start + Duration::from_secs(25)),
            "the cap holds"
        );
    }

    #[test]
    fn hard_timeout_is_not_extended_by_activity_and_is_capped_by_tenant_policy() {
        let start = Instant::now();
        let mut clock = Clock::start(Lifetime::for_create(10, None, Some(25)), start);

        clock.touch(start + Duration::from_secs(9));
        assert!(
            clock.expired(start + Duration::from_secs(10)),
            "touch must not extend a hard timeout_sec deadline"
        );

        // Extending past the tenant cap is bounded by the tenant cap.
        clock.extend(
            Some(Duration::from_secs(600)),
            start + Duration::from_secs(5),
        );
        assert!(!clock.expired(start + Duration::from_secs(24)));
        assert!(clock.expired(start + Duration::from_secs(25)));

        // A request timeout exceeding tenant_max is clamped at creation.
        let clamped = Clock::start(Lifetime::for_create(120, None, Some(25)), start);
        assert!(clamped.expired(start + Duration::from_secs(25)));
    }

    #[test]
    fn zero_is_no_timeout_and_extend_replaces_it() {
        let start = Instant::now();
        let mut clock = Clock::start(Lifetime::for_create(0, None, None), start);

        assert_eq!(clock.deadline(), None);
        assert!(!clock.expired(start + Duration::from_secs(1_000_000)));
        clock.extend(
            Some(Duration::from_secs(5)),
            start + Duration::from_secs(100),
        );
        assert!(clock.expired(start + Duration::from_secs(105)));
        clock.extend(None, start + Duration::from_secs(100));
        assert_eq!(clock.deadline(), None);
    }
}
