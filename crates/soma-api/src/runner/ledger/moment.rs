//! The clocks an entry's deadlines are kept on.

use std::{
    fs,
    sync::OnceLock,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};

/// One write on the wall clock, which can be set, and on the host's, which cannot.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Written {
    unix_ms: u64,
    boot_id: String,
    uptime_ms: u64,
}

/// One moment on both clocks, which is what turns an instant into a wall-clock time and back.
#[derive(Clone, Copy, Debug)]
pub struct Moment {
    pub instant: Instant,
    pub wall: SystemTime,
    /// The host's boot and how long ago it was, where the host says.
    boot: Option<(&'static str, Duration)>,
}

/// The kernel's identity of this boot, read once.
fn boot_id() -> Option<&'static str> {
    static BOOT: OnceLock<Option<String>> = OnceLock::new();
    BOOT.get_or_init(|| {
        let id = fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
        Some(id.trim().to_owned()).filter(|id| !id.is_empty())
    })
    .as_deref()
}

fn uptime() -> Option<Duration> {
    let stated = fs::read_to_string("/proc/uptime").ok()?;
    let seconds = stated.split_whitespace().next()?.parse().ok()?;
    Duration::try_from_secs_f64(seconds).ok()
}

fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

impl Moment {
    #[must_use]
    pub fn now() -> Self {
        Self {
            instant: Instant::now(),
            wall: SystemTime::now(),
            boot: boot_id().zip(uptime()),
        }
    }

    pub(super) fn unix_ms(self, instant: Instant) -> u64 {
        let wall = if instant >= self.instant {
            self.wall.checked_add(instant - self.instant)
        } else {
            self.wall.checked_sub(self.instant - instant)
        };
        wall.and_then(|wall| wall.duration_since(UNIX_EPOCH).ok())
            .map_or(0, millis)
    }

    pub(super) fn written(self) -> Option<Written> {
        self.boot.map(|(id, uptime)| Written {
            unix_ms: self.unix_ms(self.instant),
            boot_id: id.to_owned(),
            uptime_ms: millis(uptime),
        })
    }

    /// This moment as the wall clock of `written` would tell it had it never been set since, or
    /// as it is told now when the two are not of one boot.
    pub(super) fn on_the_clock_of(self, written: Option<&Written>) -> Self {
        let wall = written.zip(self.boot).and_then(|(written, (id, uptime))| {
            let passed = millis(uptime).checked_sub(written.uptime_ms)?;
            let now = Duration::from_millis(written.unix_ms.checked_add(passed)?);
            (written.boot_id == id).then(|| UNIX_EPOCH.checked_add(now))?
        });
        Self {
            wall: wall.unwrap_or(self.wall),
            ..self
        }
    }

    /// The instant of a recorded wall-clock time. One this process cannot represent is read as
    /// now, which ends a deadline at once rather than never.
    pub(super) fn instant(self, unix_ms: u64) -> Instant {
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

#[cfg(test)]
mod tests {
    use super::{super::Saved, Duration, Instant, Moment, SystemTime};
    use crate::runner::{
        idle::{Clock, Lifetime},
        owner::Owner,
    };

    /// The wall clock was set an hour ahead while the service was down, and a restart then ended
    /// every sandbox with less than an hour left; set back, it let them outlive their tenant's cap.
    #[test]
    fn a_wall_clock_set_between_two_starts_moves_no_deadline_on_the_same_boot() {
        const HOUR: Duration = Duration::from_hours(1);
        let instant = Instant::now() + 2 * HOUR;
        let wall = SystemTime::now();
        let at = |wall, boot, minutes| Moment {
            instant,
            wall,
            boot: Some((boot, HOUR + Duration::from_mins(minutes))),
        };
        let owner = Owner {
            tenant_id: "tenant".to_owned(),
            key_id: None,
            project_id: None,
            scope_id: None,
            created: instant,
            slot: std::sync::Arc::default(),
        };
        let clock = Clock::start(Lifetime::from_seconds(600, Some(1_800)), instant);
        let saved = Saved::of(&owner, &clock, false, at(wall, "boot", 0));

        for set in [wall + HOUR, wall - HOUR] {
            let (_, resumed) = saved.resume(at(set, "boot", 5));
            let left = resumed.limits().2.expect("a cap") - instant;
            assert_eq!(left.as_secs().next_multiple_of(60), 25 * 60, "{left:?}");
        }
        // Another boot tells no elapsed time, so there the wall clock decides.
        let (_, resumed) = saved.resume(at(wall + HOUR, "another", 5));
        assert!(resumed.hard_expired(instant));
    }
}
