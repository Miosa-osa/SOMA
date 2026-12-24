use serde::Deserialize;

use crate::runner::keys::{Projects, Scopes};

/// One line of the control-plane key and policy feed (contract C3).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FeedEvent {
    SnapshotBegin {
        seq: u64,
    },
    KeyUpsert {
        seq: u64,
        key_hash: String,
        key_id: String,
        tenant_id: String,
        user_id: Option<String>,
        projects: ProjectScope,
        /// The key's scope list; [`Scopes::Unstated`] when the line carries none.
        scopes: Scopes,
        rate_per_s: Option<u32>,
    },
    KeyRevoke {
        seq: u64,
        key_hash: String,
    },
    TenantPolicy {
        seq: u64,
        tenant_id: String,
        soma: bool,
        suspended: bool,
        max_concurrent_share: Option<u32>,
        default_timeout_s: Option<u64>,
        max_lifetime_s: Option<u64>,
    },
    SnapshotEnd {
        seq: u64,
    },
    Heartbeat {
        seq: u64,
    },
    /// An event kind this runner does not know yet. It counts for the sequence only:
    /// it neither makes the table current nor puts it in doubt, so a newer control plane can add
    /// kinds without breaking older runners, as long as it still sends its heartbeats.
    Unknown {
        seq: u64,
    },
}

/// `projects` on the wire: the string `"*"` or a list of project ids.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(untagged)]
pub enum ProjectScope {
    Wildcard(Wildcard),
    Only(Vec<String>),
}

/// The literal `"*"`, and nothing else.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
pub enum Wildcard {
    #[serde(rename = "*")]
    All,
}

impl ProjectScope {
    #[must_use]
    pub fn to_projects(&self) -> Projects {
        match self {
            Self::Wildcard(Wildcard::All) => Projects::All,
            Self::Only(projects) => Projects::Only(projects.iter().cloned().collect()),
        }
    }
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Known {
    SnapshotBegin {
        seq: u64,
    },
    KeyUpsert {
        seq: u64,
        key_hash: String,
        key_id: String,
        tenant_id: String,
        user_id: Option<String>,
        projects: ProjectScope,
        #[serde(default, deserialize_with = "crate::runner::scopes::stated")]
        scopes: Scopes,
        #[serde(default, deserialize_with = "lenient_rate")]
        rate_per_s: Option<u32>,
    },
    KeyRevoke {
        seq: u64,
        key_hash: String,
    },
    TenantPolicy {
        seq: u64,
        tenant_id: String,
        soma: bool,
        suspended: bool,
        #[serde(default, deserialize_with = "lenient_count")]
        max_concurrent_share: Option<u32>,
        // Required by contract C3; a control plane that leaves it out gets the runner's own
        // default rather than a refused policy.
        #[serde(default, deserialize_with = "lenient_count")]
        default_timeout_s: Option<u64>,
        /// C7: the tenant's cap on a sandbox's life; absent or null is no cap.
        #[serde(default, deserialize_with = "lenient_count")]
        max_lifetime_s: Option<u64>,
    },
    SnapshotEnd {
        seq: u64,
    },
    Heartbeat {
        seq: u64,
    },
}

/// `rate_per_s` as any JSON number: a control plane that sends `10.0` means 10. A fraction
/// rounds up and anything below 1 is 1, so a key is never throttled to nothing by a rounding.
fn lenient_rate<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<u32>, D::Error> {
    let Some(rate) = Option::<f64>::deserialize(deserializer)? else {
        return Ok(None);
    };
    let rounded = rate.ceil().clamp(1.0, f64::from(u32::MAX));
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "clamped to 1..=u32::MAX and whole just above"
    )]
    Ok(Some(rounded as u32))
}

/// A policy limit as any JSON number: `10.0` means 10, and a fraction rounds down, to the
/// stricter limit. A policy must not be dropped over how a number was written, because the same
/// line carries the tenant's suspension. A negative or non-finite number is still refused.
fn lenient_count<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: TryFrom<u64>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Number {
        Whole(u64),
        Fraction(f64),
    }
    let whole = match Option::<Number>::deserialize(deserializer)? {
        None => return Ok(None),
        Some(Number::Whole(whole)) => whole,
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            clippy::cast_precision_loss,
            reason = "checked to lie in 0..=u64::MAX; the cast saturates at the top"
        )]
        Some(Number::Fraction(number)) if (0.0..=u64::MAX as f64).contains(&number) => {
            number.floor() as u64
        }
        Some(Number::Fraction(_)) => {
            return Err(serde::de::Error::custom("a limit is not a count"));
        }
    };
    T::try_from(whole)
        .map(Some)
        .map_err(|_| serde::de::Error::custom("a limit is out of range"))
}

/// What can still be read of a line that is no usable event.
#[derive(Debug, Default)]
pub struct Named {
    pub seq: Option<u64>,
    pub kind: Option<String>,
    pub key_hash: Option<[u8; 32]>,
    pub tenant_id: Option<String>,
}

impl Named {
    /// Reads each part on its own, so that one bad field hides no other.
    #[must_use]
    pub fn of(line: &str) -> Self {
        let Ok(line) = serde_json::from_str::<serde_json::Value>(line) else {
            return Self::default();
        };
        let text = |name: &str| line.get(name).and_then(serde_json::Value::as_str);
        Self {
            seq: line.get("seq").and_then(serde_json::Value::as_u64),
            kind: text("kind").map(str::to_owned),
            key_hash: text("key_hash").and_then(crate::runner::ids::decode_sha256_hex),
            tenant_id: text("tenant_id").map(str::to_owned),
        }
    }
}

#[derive(Deserialize)]
struct Header {
    seq: u64,
    kind: String,
}

const KNOWN_KINDS: [&str; 6] = [
    "snapshot_begin",
    "key_upsert",
    "key_revoke",
    "tenant_policy",
    "snapshot_end",
    "heartbeat",
];

impl FeedEvent {
    /// Parses one feed line.
    ///
    /// # Errors
    ///
    /// Returns the JSON error for a line that is not an event, or a known event that is missing
    /// a field it requires. An unknown kind is not an error.
    pub fn parse(line: &str) -> Result<Self, serde_json::Error> {
        match serde_json::from_str::<Known>(line) {
            Ok(known) => Ok(known.into()),
            Err(error) => {
                let header: Header = serde_json::from_str(line)?;
                if KNOWN_KINDS.contains(&header.kind.as_str()) {
                    Err(error)
                } else {
                    Ok(Self::Unknown { seq: header.seq })
                }
            }
        }
    }

    #[must_use]
    pub const fn seq(&self) -> u64 {
        match self {
            Self::SnapshotBegin { seq }
            | Self::KeyUpsert { seq, .. }
            | Self::KeyRevoke { seq, .. }
            | Self::TenantPolicy { seq, .. }
            | Self::SnapshotEnd { seq }
            | Self::Heartbeat { seq }
            | Self::Unknown { seq } => *seq,
        }
    }
}

impl From<Known> for FeedEvent {
    fn from(known: Known) -> Self {
        match known {
            Known::SnapshotBegin { seq } => Self::SnapshotBegin { seq },
            Known::KeyUpsert {
                seq,
                key_hash,
                key_id,
                tenant_id,
                user_id,
                projects,
                scopes,
                rate_per_s,
            } => Self::KeyUpsert {
                seq,
                key_hash,
                key_id,
                tenant_id,
                user_id,
                projects,
                scopes,
                rate_per_s,
            },
            Known::KeyRevoke { seq, key_hash } => Self::KeyRevoke { seq, key_hash },
            Known::TenantPolicy {
                seq,
                tenant_id,
                soma,
                suspended,
                max_concurrent_share,
                default_timeout_s,
                max_lifetime_s,
            } => Self::TenantPolicy {
                seq,
                tenant_id,
                soma,
                suspended,
                max_concurrent_share,
                default_timeout_s,
                max_lifetime_s,
            },
            Known::SnapshotEnd { seq } => Self::SnapshotEnd { seq },
            Known::Heartbeat { seq } => Self::Heartbeat { seq },
        }
    }
}

#[cfg(test)]
#[path = "feed_tests.rs"]
mod tests;
