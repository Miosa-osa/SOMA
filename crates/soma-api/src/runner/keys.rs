use std::{
    collections::HashMap,
    sync::{
        Arc, RwLock,
        atomic::{AtomicI64, AtomicU16, Ordering},
    },
    time::Instant,
};

use sha2::{Digest, Sha256};

pub use crate::runner::principal::{
    Joined, KeyRecord, PlanLimits, Principal, Projects, Refusal, Scopes, Tenant, TenantPolicy,
};
use entries::Entries;
use follow::{Basis, Staging};

use crate::runner::{feed::FeedEvent, ids::decode_sha256_hex, journal::ExpireReason};

/// The in-memory key and policy table the control-plane feed fills.
///
/// Lookups never touch the network: a key that is not here is refused. The table is replaced
/// whole at the end of a snapshot, so a key revoked while the feed was away disappears with the
/// snapshot that no longer lists it, and deltas between snapshots apply in place. How far the
/// table can be relied on, and what a lost line costs, is in `key_follow.rs`.
#[derive(Debug)]
pub struct KeyTable {
    state: RwLock<State>,
    /// The runner protocol the control plane states for itself; zero while it states none.
    protocol: AtomicU16,
}

#[derive(Debug)]
struct State {
    live: Entries,
    /// The table being rebuilt between `snapshot_begin` and `snapshot_end`.
    staging: Option<Staging>,
    last_seq: u64,
    /// The last moment the live table was known to be current, or startup before a snapshot ended.
    current_at: Instant,
    /// What the live table stands on, and so whether a connection may go on by number.
    basis: Basis,
    /// A line was lost since, which only a full snapshot can make good.
    doubted: bool,
    /// When a full snapshot was last asked for over a lost line.
    asked: Option<Instant>,
    /// Live sandbox counts per tenant. Kept outside the entries so that neither a snapshot nor
    /// a policy change forgets sandboxes that are running.
    counters: HashMap<String, Arc<AtomicI64>>,
    /// The scopes the feed last stated for each key, which an upsert that states none keeps.
    stated: HashMap<[u8; 32], Scopes>,
    /// The revoked keys whose stated scopes are still remembered, oldest first.
    revoked: std::collections::VecDeque<[u8; 32]>,
}

/// A feed event the table could not accept, which ends the feed connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FeedViolation {
    /// `seq` did not increase, so the stream is not the one this table has been following.
    SequenceRegressed { last: u64, received: u64 },
    /// A `key_hash` that is not 64 hex digits.
    MalformedKeyHash,
    /// `snapshot_end` without a `snapshot_begin`.
    UnopenedSnapshot,
}

impl Default for KeyTable {
    fn default() -> Self {
        Self::new()
    }
}

impl KeyTable {
    #[must_use]
    pub fn new() -> Self {
        Self {
            state: RwLock::new(State {
                live: Entries::default(),
                staging: None,
                last_seq: 0,
                current_at: Instant::now(),
                basis: Basis::Unloaded,
                doubted: false,
                asked: None,
                counters: HashMap::new(),
                stated: HashMap::new(),
                revoked: std::collections::VecDeque::new(),
            }),
            protocol: AtomicU16::new(0),
        }
    }

    /// Records the runner protocol the control plane at the other end of the feed states.
    pub fn follows_protocol(&self, stated: Option<u16>) {
        self.protocol.store(stated.unwrap_or(0), Ordering::Release);
    }

    /// Whether the control plane last followed stated runner protocol `version` or a later one.
    #[must_use]
    pub fn speaks(&self, version: u16) -> bool {
        self.protocol.load(Ordering::Acquire) >= version
    }

    /// The last sequence number applied, which is the `after` a reconnecting feed asks for.
    #[must_use]
    pub fn last_seq(&self) -> u64 {
        self.read().last_seq
    }

    /// Applies one feed event.
    ///
    /// # Errors
    ///
    /// Returns the violation when the event cannot belong to the stream this table follows. The
    /// event is then lost, which [`Self::take`] accounts for.
    pub fn apply(&self, event: &FeedEvent, now: Instant) -> Result<(), FeedViolation> {
        let mut state = self.write();
        let seq = event.seq();
        // A snapshot is a reset point and may be numbered below the last applied event.
        let resync = matches!(event, FeedEvent::SnapshotBegin { .. });
        if seq <= state.last_seq && !resync {
            return Err(FeedViolation::SequenceRegressed {
                last: state.last_seq,
                received: seq,
            });
        }
        match event {
            FeedEvent::SnapshotBegin { .. } => state.open_snapshot(now),
            FeedEvent::SnapshotEnd { .. } => {
                let staged = state
                    .staging
                    .take()
                    .ok_or(FeedViolation::UnopenedSnapshot)?;
                state.replace_live(staged);
            }
            FeedEvent::KeyUpsert { key_hash, .. } => {
                let hash = decode_sha256_hex(key_hash).ok_or(FeedViolation::MalformedKeyHash)?;
                state.upsert_key(hash, event);
            }
            FeedEvent::KeyRevoke { key_hash, .. } => {
                let hash = decode_sha256_hex(key_hash).ok_or(FeedViolation::MalformedKeyHash)?;
                state.revoke_key(&hash);
            }
            FeedEvent::TenantPolicy {
                tenant_id,
                soma,
                suspended,
                max_concurrent_share,
                default_timeout_s,
                max_lifetime_s,
                plan,
                ..
            } => {
                let policy = TenantPolicy {
                    soma: *soma,
                    suspended: *suspended,
                    max_concurrent_share: *max_concurrent_share,
                    default_timeout_seconds: *default_timeout_s,
                    max_lifetime_seconds: *max_lifetime_s,
                    plan: *plan,
                };
                let counter = state.counter(tenant_id);
                let tenant = Arc::new(Tenant::new(policy, counter));
                state.target().upsert_tenant(tenant_id, &tenant);
            }
            FeedEvent::Heartbeat { .. } => state.caught_up(now),
            FeedEvent::Unknown { .. } => {}
        }
        state.last_seq = seq;
        Ok(())
    }

    /// Admits the caller behind an `Authorization` header value, or says why not.
    ///
    /// # Errors
    ///
    /// Returns [`Refusal::Unauthorized`] for a missing, non-`msk_`, or unknown token,
    /// [`Refusal::NotLoaded`] for a well-formed token the table lacks before any snapshot has ended,
    /// and [`Refusal::Forbidden`] for a known key whose tenant may not use the runner.
    pub fn admit(&self, authorization: Option<&str>) -> Result<Principal, Refusal> {
        self.admit_hash(&Self::hash_of(authorization).ok_or(Refusal::Unauthorized)?)
    }

    /// The hash the table knows a well-formed token of an `Authorization` header value by.
    #[must_use]
    pub fn hash_of(authorization: Option<&str>) -> Option<[u8; 32]> {
        let token = authorization?.strip_prefix("Bearer ")?;
        token
            .starts_with("msk_")
            .then(|| Sha256::digest(token.as_bytes()).into())
    }

    /// [`Self::admit`] for a caller that keeps the hash of its token and not the token.
    ///
    /// A key admitted once is taken out of the table only by its revoke, or by a completed
    /// snapshot that no longer lists it. A feed that is late or away takes none out.
    ///
    /// # Errors
    ///
    /// Returns what [`Self::admit`] does.
    pub fn admit_hash(&self, hash: &[u8; 32]) -> Result<Principal, Refusal> {
        let state = self.read();
        let joined = state.live.keys.get(hash).cloned();
        let joined = joined.ok_or(if state.basis == Basis::Unloaded {
            Refusal::NotLoaded
        } else {
            Refusal::Unauthorized
        })?;
        drop(state);
        // A tenant the feed has published no policy for is refused, not assumed enabled: the
        // runner only ever serves tenants the control plane has positively turned on.
        let tenant = joined.tenant.clone().ok_or(Refusal::Forbidden)?;
        if !tenant.policy.soma || tenant.policy.suspended {
            return Err(Refusal::Forbidden);
        }
        Ok(Principal {
            key: Arc::clone(&joined.key),
            tenant,
        })
    }

    /// The live sandbox counter of `tenant_id`, created if the feed has not named it yet.
    #[must_use]
    pub fn counter(&self, tenant_id: &str) -> Arc<AtomicI64> {
        self.write().counter(tenant_id)
    }

    /// Why the feed says `tenant_id` may no longer hold sandboxes on this runner, if it does:
    /// `suspended` or `soma_disabled`, the journal's expire reasons (contract C4).
    ///
    /// Only a published policy says so; a tenant the table has not heard of keeps its
    /// sandboxes, so a feed outage never empties a host.
    #[must_use]
    pub fn reap_reason(&self, tenant_id: &str) -> Option<ExpireReason> {
        let state = self.read();
        let policy = state.live.tenants.get(tenant_id)?.policy;
        if policy.suspended {
            Some(ExpireReason::Suspended)
        } else if !policy.soma {
            Some(ExpireReason::SomaDisabled)
        } else {
            None
        }
    }

    /// The number of keys the live table holds.
    #[must_use]
    pub fn key_count(&self) -> usize {
        self.read().live.keys.len()
    }

    fn read(&self) -> std::sync::RwLockReadGuard<'_, State> {
        self.state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn write(&self) -> std::sync::RwLockWriteGuard<'_, State> {
        self.state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl State {
    fn counter(&mut self, tenant_id: &str) -> Arc<AtomicI64> {
        Arc::clone(self.counters.entry(tenant_id.to_owned()).or_default())
    }

    /// Where a data event lands: the snapshot being built, or the live table between snapshots.
    fn target(&mut self) -> &mut Entries {
        self.staging
            .as_mut()
            .map_or(&mut self.live, |staging| &mut staging.entries)
    }
}

#[path = "key_entries.rs"]
mod entries;
#[path = "key_follow.rs"]
mod follow;
#[cfg(test)]
#[path = "keys_sequence_tests.rs"]
mod sequence_tests;
#[cfg(test)]
#[path = "keys_tests.rs"]
pub(crate) mod tests;
