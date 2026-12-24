//! The key table's records: one per key hash, joined with its tenant.

use std::{collections::HashMap, sync::Arc};

use crate::runner::{
    feed::FeedEvent,
    principal::{Joined, KeyRecord, Scopes, Tenant},
};

/// How many revoked keys keep their stated scopes between snapshots.
pub(super) const REVOKED_SCOPES_KEPT: usize = 1024;

/// One record per key hash, already joined with its tenant (contract C3).
#[derive(Debug, Default)]
pub(super) struct Entries {
    pub(super) keys: HashMap<[u8; 32], Arc<Joined>>,
    pub(super) tenants: HashMap<String, Arc<Tenant>>,
}

impl Entries {
    pub(super) fn upsert_key(&mut self, hash: [u8; 32], key: KeyRecord) {
        let tenant = self.tenants.get(&key.tenant_id).cloned();
        let key = Arc::new(key);
        self.keys.insert(hash, Arc::new(Joined { key, tenant }));
    }

    /// Installs a tenant policy and re-joins that tenant's keys to it.
    ///
    /// This walks the keys, which is the price of a single lookup on every request: a policy
    /// change is rare, an admission is not.
    pub(super) fn upsert_tenant(&mut self, tenant_id: &str, tenant: &Arc<Tenant>) {
        self.tenants
            .insert(tenant_id.to_owned(), Arc::clone(tenant));
        for joined in self.keys.values_mut() {
            if joined.key.tenant_id == tenant_id {
                *joined = Arc::new(Joined {
                    key: Arc::clone(&joined.key),
                    tenant: Some(Arc::clone(tenant)),
                });
            }
        }
    }

    /// Takes a tenant out, so that its keys are refused as those of a tenant never published.
    pub(super) fn withhold_tenant(&mut self, tenant_id: &str) {
        self.tenants.remove(tenant_id);
        for joined in self.keys.values_mut() {
            if joined.key.tenant_id == tenant_id {
                let key = Arc::clone(&joined.key);
                *joined = Arc::new(Joined { key, tenant: None });
            }
        }
    }
}

impl super::State {
    /// Installs the key a `key_upsert` names, under the scopes the feed last stated for it.
    ///
    /// An upsert that states no scopes is what a control plane older than the field sends. It
    /// is also what a rolled-back control plane, or one that dropped the field, sends for a key
    /// it restricted a moment ago, and the runner cannot tell the three apart. A key whose
    /// scopes the feed has stated therefore keeps them until the feed states others: an
    /// omission does not widen a key this table still remembers. A key the feed has never
    /// stated scopes for is left [`Scopes::Unstated`], and so is one this table has forgotten:
    /// after a snapshot that left it out, or revoked more than [`REVOKED_SCOPES_KEPT`] revokes
    /// ago (see [`Self::revoke_key`]).
    pub(super) fn upsert_key(&mut self, hash: [u8; 32], event: &FeedEvent) {
        let FeedEvent::KeyUpsert {
            key_id,
            tenant_id,
            user_id,
            projects,
            scopes,
            rate_per_s,
            ..
        } = event
        else {
            return;
        };
        let scopes = match scopes {
            Scopes::Granted(_) => {
                self.stated.insert(hash, scopes.clone());
                scopes.clone()
            }
            Scopes::Unstated => self.stated.get(&hash).cloned().unwrap_or_default(),
        };
        let record = KeyRecord {
            key_id: key_id.clone(),
            tenant_id: tenant_id.clone(),
            user_id: user_id.clone(),
            projects: projects.to_projects(),
            scopes,
            rate_per_second: *rate_per_s,
        };
        self.target().upsert_key(hash, record);
    }

    /// Takes a revoked key out of the table, and keeps its stated scopes for a while.
    ///
    /// A revoke reaches the live table even mid-snapshot: the snapshot being built may have
    /// listed the key first, and the live table must not serve it until it ends.
    ///
    /// The key's scopes are kept so that a key revoked and published again without them is not
    /// widened. Only the last [`REVOKED_SCOPES_KEPT`] revoked keys are remembered that way: a
    /// feed that mints and revokes keys for as long as it stays connected would otherwise grow
    /// this table without bound, where the key table itself shrinks with every revoke. A key
    /// revoked longer ago than that is, to this runner, one it has not heard of.
    pub(super) fn revoke_key(&mut self, hash: &[u8; 32]) {
        self.live.keys.remove(hash);
        if let Some(staging) = self.staging.as_mut() {
            staging.entries.keys.remove(hash);
        }
        if self.stated.contains_key(hash) {
            // A key revoked a second time counts once, as the latest.
            self.revoked.retain(|revoked| revoked != hash);
            self.revoked.push_back(*hash);
        }
        while self.revoked.len() > REVOKED_SCOPES_KEPT {
            let Some(oldest) = self.revoked.pop_front() else {
                break;
            };
            // Published again since its revoke: its scopes belong to a listed key again.
            let listed = self.live.keys.contains_key(&oldest)
                || self
                    .staging
                    .as_ref()
                    .is_some_and(|staging| staging.entries.keys.contains_key(&oldest));
            if !listed {
                self.stated.remove(&oldest);
            }
        }
    }

    /// Drops the remembered scopes of every key the snapshot that just ended does not list.
    ///
    /// It bounds what is remembered to the keys the control plane lists, and to the last
    /// revoked ones between snapshots (see [`Self::revoke_key`]). A key that a whole snapshot
    /// left out is, to this runner, a key it has not heard of, exactly as after a restart.
    pub(super) fn forget_unlisted_scopes(&mut self) {
        let live = &self.live.keys;
        self.stated.retain(|hash, _| live.contains_key(hash));
        self.revoked.clear();
    }

    /// How many keys have stated scopes on record, live or revoked.
    #[cfg(test)]
    pub(super) fn stated_scopes(&self) -> usize {
        self.stated.len()
    }
}

impl super::KeyTable {
    /// The cap `tenant_id`'s policy puts on a sandbox's life: `None` until the feed has
    /// published the policy, `Some(None)` for a tenant with no cap.
    #[must_use]
    pub fn max_lifetime(&self, tenant_id: &str) -> Option<Option<std::time::Duration>> {
        let policy = self.read().live.tenants.get(tenant_id)?.policy;
        Some(
            policy
                .max_lifetime_seconds
                .map(std::time::Duration::from_secs),
        )
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::{
        super::tests::{enabled_table, event},
        REVOKED_SCOPES_KEPT,
    };
    use crate::runner::principal::Scopes;

    fn upsert(seq: usize, key: usize, scopes: &str) -> String {
        format!(
            r#"{{"seq":{seq},"kind":"key_upsert","key_hash":"{key:064x}","key_id":"k-{key}","tenant_id":"t","user_id":null,"projects":"*","scopes":{scopes},"rate_per_s":null}}"#
        )
    }

    /// A feed that stays connected and mints and revokes scoped keys used to leave every one
    /// of them on record until the next snapshot. The record now holds the last revoked keys
    /// only, and those still keep their scopes when they are published again without them.
    #[test]
    fn revoked_keys_keep_their_scopes_only_up_to_a_bound() {
        let table = enabled_table();
        let now = Instant::now();
        let before = table.read().stated_scopes();
        let minted = REVOKED_SCOPES_KEPT + 200;
        let mut seq = usize::try_from(table.last_seq()).expect("seq");
        for key in 1..=minted {
            for line in [
                upsert(seq + 1, key, r#"["sandboxes:create"]"#),
                format!(
                    r#"{{"seq":{},"kind":"key_revoke","key_hash":"{key:064x}"}}"#,
                    seq + 2
                ),
            ] {
                table.apply(&event(&line), now).expect("applies");
            }
            seq += 2;
        }
        assert_eq!(
            table.read().stated_scopes(),
            before + REVOKED_SCOPES_KEPT,
            "every revoked key is still on record"
        );

        // The last key revoked is remembered, the first is not.
        for (key, kept) in [(minted, true), (1, false)] {
            seq += 1;
            table
                .apply(&event(&upsert(seq, key, "null")), now)
                .expect("applies");
            let mut hash = [0_u8; 32];
            hash[24..].copy_from_slice(&u64::try_from(key).expect("key").to_be_bytes());
            let scopes = table.read().live.keys[&hash].key.scopes.clone();
            assert_eq!(scopes != Scopes::Unstated, kept, "key {key}");
        }
    }
}
