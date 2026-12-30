//! The hour an expired Suspension stays before the sweep destroys it (ADR 0034).
//!
//! A clock that is wrong can be set right in that hour, and what a wrong clock destroyed never
//! came back. The hour is counted by how long the host has been up, because the wall clock is
//! what is in doubt, and it begins when a sweep first sees the Suspension expired. That is noted
//! beside the store, so a restart of the service does not begin it again. A reboot does: how
//! long the host was down is known only to the clock that is in doubt.

use std::{path::PathBuf, time::Duration};

use serde::{Deserialize, Serialize};
use soma_hostd::SuspensionId;

use super::{
    custody::write_durably,
    store::{Suspensions, create_private},
};

const GRACE: Duration = Duration::from_hours(1);
/// Turns the hour off: an expired Suspension then goes at the next sweep.
const SWITCH: &str = "SOMA_SUSPENSION_EXPIRY_GRACE";
const BOOT_ID: &str = "/proc/sys/kernel/random/boot_id";

/// How long an expired Suspension is kept on this host.
pub(super) fn stated() -> Duration {
    kept_for(std::env::var(SWITCH).ok().as_deref())
}

fn kept_for(value: Option<&str>) -> Duration {
    let off = value.is_some_and(|value| {
        ["0", "off", "false"].contains(&value.trim().to_ascii_lowercase().as_str())
    });
    if off { Duration::ZERO } else { GRACE }
}

/// A moment by a clock nobody sets.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(super) struct Moment {
    pub(super) boot: String,
    pub(super) uptime: Duration,
}

impl Moment {
    /// Now, or nothing on a host that does not say how long it has been up.
    pub(super) fn now() -> Option<Self> {
        let uptime = std::fs::read_to_string("/proc/uptime").ok()?;
        let seconds = uptime.split_whitespace().next()?.parse().ok()?;
        Some(Self {
            boot: std::fs::read_to_string(BOOT_ID).ok()?.trim().to_owned(),
            uptime: Duration::try_from_secs_f64(seconds).ok()?,
        })
    }
}

/// When a sweep first saw a Suspension expired.
#[derive(Deserialize, Serialize)]
struct Seen {
    /// The expiry it was judged by. The same suspension sent again seals under the same
    /// identity, and a note left of the earlier one says nothing of it.
    expires_unix: u64,
    at: Moment,
}

impl Suspensions {
    pub(super) fn expired_path(&self, id: SuspensionId) -> PathBuf {
        self.root.join("expired").join(id.hex())
    }

    /// Whether an expired Suspension has been kept for its hour. A note that is missing or does
    /// not read says that it has not, and so does a host that does not say how long it is up.
    pub(super) fn kept_its_hour(
        &self,
        id: SuspensionId,
        expires_unix: u64,
        now: Option<&Moment>,
    ) -> bool {
        self.stated.expiry_grace.is_zero()
            || now.is_some_and(|now| {
                self.seen_expired(id, expires_unix, now)
                    .is_some_and(|since| {
                        now.uptime.saturating_sub(since) >= self.stated.expiry_grace
                    })
            })
    }

    /// Notes, durably, that `id` is expired, unless that was noted since the host started.
    pub(super) fn note_expired(
        &self,
        id: SuspensionId,
        expires_unix: u64,
        now: Option<&Moment>,
    ) -> std::io::Result<()> {
        let Some(now) = now else {
            return Ok(());
        };
        if self.seen_expired(id, expires_unix, now).is_some() {
            return Ok(());
        }
        let path = self.expired_path(id);
        create_private(path.parent().unwrap_or(&path))?;
        let seen = Seen {
            expires_unix,
            at: now.clone(),
        };
        write_durably(&path, &serde_json::to_vec(&seen)?)
    }

    /// Forgets that `id` was seen expired: it is gone, or the clock says that it is not expired.
    pub(super) fn forget_expired(&self, id: SuspensionId) -> std::io::Result<()> {
        match std::fs::remove_file(self.expired_path(id)) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        }
    }

    /// How long the host had been up when `id` was first seen expired, in the boot of `now`.
    fn seen_expired(&self, id: SuspensionId, expires_unix: u64, now: &Moment) -> Option<Duration> {
        let bytes = std::fs::read(self.expired_path(id)).ok()?;
        let seen: Seen = serde_json::from_slice(&bytes).ok()?;
        (seen.expires_unix == expires_unix && seen.at.boot == now.boot).then_some(seen.at.uptime)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_expired_suspension_is_kept_for_an_hour_unless_the_operator_turns_it_off() {
        for on in [None, Some(""), Some("1"), Some("on")] {
            assert_eq!(kept_for(on), GRACE, "{on:?}");
        }
        for off in ["0", "off", "FALSE", " 0 "] {
            assert_eq!(kept_for(Some(off)), Duration::ZERO, "{off:?}");
        }
    }
}
