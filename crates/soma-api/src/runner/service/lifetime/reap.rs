//! The reaper: ends every sandbox whose time has run out or whose tenant is suspended.
//!
//! An ending waits for its sandbox's turn and then for the machine's host, for up to two and a half
//! minutes together, so a few run beside each other ([`Backend::reapers`]) and one tenant's have a
//! smaller share of those. A slow one then delays no other tenant's.
//!
//! [`Backend::reapers`]: crate::runner::Backend::reapers

use std::{collections::HashMap, time::Instant};

use tokio::task::JoinSet;

use crate::runner::{
    REAP_INTERVAL,
    journal::{Entry, EntryKind, ExpireReason},
    sandboxes::Owner,
};

use super::{Release, Released, Runner, millis};

impl Runner {
    /// One pass of contract C7: destroys every sandbox whose lifetime has run out or whose
    /// tenant is suspended, and forgets old destroyed ones.
    ///
    /// A sandbox is claimed only when there is a place to end it in, and until then it serves on as
    /// far as its time allows. While an ending runs, the pass looks for sandboxes that have run out
    /// meanwhile, and it returns once none is being ended. One whose destroy gave up is left for a
    /// sweep interval.
    ///
    /// Egress windows are not closed here. A destroy can wait for its sandbox's turn, and a
    /// window that has run out does not wait behind it: see [`Self::sweep_windows`].
    ///
    /// The fast lane's sandboxes expired on the control plane's schedule; a runner sandbox has
    /// no one else to end it, so the runner does, and journals it as `expire`.
    /// The control plane's own reaper stays as a backstop.
    pub async fn reap(&self) {
        let places = self.backend.reapers();
        let mut endings = JoinSet::new();
        let mut tenants: HashMap<String, usize> = HashMap::new();
        let mut gave_up = HashMap::new();
        loop {
            let now = Instant::now();
            self.sandboxes.sweep(now);
            // A sandbox whose record is gone takes its network record with it.
            self.forget_gone_windows();
            let keys = &self.keys;
            self.sandboxes
                .cap_unrecorded(|tenant| keys.max_lifetime(tenant));
            gave_up.retain(|_, at| now.saturating_duration_since(*at) < REAP_INTERVAL);
            let mut free = places.at_once.saturating_sub(endings.len());
            let claimed = self.sandboxes.claim_expired_if(
                now,
                |tenant| keys.reap_reason(tenant),
                |id, tenant| {
                    let held = tenants.get(tenant).copied().unwrap_or(0);
                    if free == 0 || held >= places.per_tenant || gave_up.contains_key(id) {
                        return false;
                    }
                    free -= 1;
                    tenants.insert(tenant.to_owned(), held + 1);
                    true
                },
            );
            for (id, owner, reason) in claimed {
                // The runner's own work: it takes no tenant's admission place.
                let release = self.release(&id, self.backend.clone());
                endings.spawn(async move { (id, owner, reason, release.await) });
            }
            if endings.is_empty() {
                return;
            }
            let ended = tokio::select! {
                ended = endings.join_next() => ended,
                () = tokio::time::sleep(REAP_INTERVAL) => None,
            };
            let Some(Ok((id, owner, reason, release))) = ended else {
                continue;
            };
            if let Some(held) = tenants.get_mut(&owner.tenant_id) {
                *held -= 1;
            }
            if let Released::Gone(at) = release.outcome {
                self.journal
                    .record(expired(id.to_string(), &owner, reason, at, &release));
            } else {
                gave_up.insert(id, Instant::now());
            }
        }
    }
}

/// The `expire` line of a sandbox the reaper ended `at` this instant.
fn expired(
    sandbox_id: String,
    owner: &Owner,
    reason: ExpireReason,
    at: Instant,
    release: &Release,
) -> Entry {
    Entry {
        kind: EntryKind::Expire,
        tenant_id: owner.tenant_id.clone(),
        key_id: owner.key_id.clone(),
        project_id: owner.project_id.clone(),
        sandbox_id: Some(sandbox_id),
        status: 200,
        ms: release
            .timing
            .map_or(0, |call| millis(call.pool + call.exec)),
        exit_code: None,
        cpu_ms: None,
        lifetime_ms: Some(millis(at.saturating_duration_since(owner.created))),
        reason: Some(reason),
        launch: None,
        refusal: None,
        held_disk_bytes: None,
        size: None,
    }
}
