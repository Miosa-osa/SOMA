//! Re-adopting, after a restart, the sandboxes the state store still holds.

use std::{
    sync::atomic::Ordering,
    time::{Duration, Instant},
};

use soma::{InstanceId, SandboxPhase};

use crate::runner::{idle::Lifetime, ids::SandboxId, sandboxes::Owner};

use super::{Runner, TENANT_LABEL_PREFIX, failure_code, routing::Route};

/// The identities of the records a listing could not decode, for the operator's log.
pub(super) fn unreadable_ids(records: &[soma::UnreadableRecord]) -> String {
    records
        .iter()
        .map(|record| record.instance_id().as_str())
        .collect::<Vec<_>>()
        .join(",")
}

/// How long a listing that failed is waited on before it is asked for again.
const RETRY: Duration = Duration::from_secs(1);
/// Listings tried before the runner starts serving without its sandboxes.
const ATTEMPTS_BEFORE_SERVING: u32 = 10;

impl Runner {
    /// Recovers the sandboxes of the previous run before this one serves.
    ///
    /// A listing that fails is retried, because a runner that serves without its sandboxes
    /// serves none of them, counts none against its tenant and reaps none. If it
    /// still fails after a bounded wait the runner starts serving anyway, and the returned task
    /// keeps trying until one listing succeeds: a sandbox created in the meantime is left as it
    /// is, and every sandbox of the earlier run is adopted the moment the store can be read.
    ///
    /// Until then a call on a sandbox this runner holds no record of is refused as busy: see
    /// `Self::awaits_recovery`.
    pub async fn recover_before_serving(self: &std::sync::Arc<Self>) {
        for _attempt in 0..ATTEMPTS_BEFORE_SERVING {
            if self.recover_sandboxes().await {
                return;
            }
            tokio::time::sleep(RETRY).await;
        }
        self.sandboxes.recovering.store(true, Ordering::Release);
        eprintln!("soma-api: runner is serving before its sandboxes were recovered; still trying");
        let runner = std::sync::Arc::clone(self);
        tokio::spawn(async move {
            while !runner.recover_sandboxes().await {
                tokio::time::sleep(RETRY).await;
            }
            runner.sandboxes.recovering.store(false, Ordering::Release);
        });
    }

    /// Whether `route` names a sandbox that may be one of the previous run still to be recovered.
    ///
    /// Every such call is answered busy. `404` would say the sandbox is gone while its machine
    /// runs, a restore would record it where the recovery then passes it over, and a fork needs its
    /// source's project, which only the recovery has.
    ///
    /// The removal of a checkpoint is not refused here. One that states the state digest is decided
    /// by the store alone, and any other is answered by its own lookup.
    pub(super) fn awaits_recovery(&self, route: Route<'_>) -> bool {
        if matches!(route, Route::DeleteSandboxCheckpoint(..)) {
            return false;
        }
        route
            .sandbox_id()
            .and_then(|raw| self.addressed(raw).ok())
            .is_some_and(|id| self.sandboxes.awaits_recovery(&id))
    }

    /// Re-adopts the sandboxes the state store still holds, so a restarted runner keeps serving
    /// them to the tenants that created them. Returns whether the store could be listed.
    ///
    /// Ownership comes from the tenant label the runner writes at create. A sandbox without one
    /// was not created here and stays unreachable through the runner. When it was created, by
    /// which key and project, and when it must end come from the runner's ledger
    /// ([`crate::runner::ledger`]); a sandbox the ledger does not know gets this runner's default
    /// idle timeout from now, and its tenant's lifetime cap once the feed has published it.
    pub async fn recover_sandboxes(&self) -> bool {
        // Sandboxes the store holds and this pass does not adopt: their ledger entries are owed
        // to the start that can.
        let mut owed = std::collections::HashSet::new();
        let listed = self.backend.call(|facade| {
            let listing = facade.list()?;
            // A stop, a destroy or a suspension of this service or of another one on the same
            // state root may be under way, so the phase alone does not say who is ending it.
            let interrupted: std::collections::HashSet<InstanceId> = listing
                .entries()
                .iter()
                .filter(|entry| matches!(entry.phase(), SandboxPhase::Terminating))
                .map(soma::SandboxEntry::instance_id)
                .filter(|id| match facade.termination_interrupted(id) {
                    Ok(interrupted) => interrupted,
                    Err(failure) => {
                        let (id, code) = (id.as_str(), failure_code(&failure));
                        eprintln!("soma-api: runner could not tell who is ending {id}: {code}");
                        false
                    }
                })
                .cloned()
                .collect();
            Ok((listing, interrupted))
        });
        let (entries, interrupted) = match listed.await {
            Ok((Ok((listing, interrupted)), _)) => {
                if !listing.unreadable().is_empty() {
                    eprintln!(
                        "soma-api: runner recovery skipped {} unreadable record(s): {}",
                        listing.unreadable().len(),
                        unreadable_ids(listing.unreadable())
                    );
                }
                owed.extend(
                    listing
                        .unreadable()
                        .iter()
                        .filter_map(|record| SandboxId::from_instance_id(record.instance_id())),
                );
                (listing.into_parts().0, interrupted)
            }
            Ok((Err(failure), _)) => {
                eprintln!(
                    "soma-api: runner could not list sandboxes to recover their owners: {}",
                    failure_code(&failure)
                );
                return false;
            }
            Err(_busy) => {
                eprintln!("soma-api: runner could not lease a facade to recover sandbox owners");
                return false;
            }
        };
        let lifetime = Lifetime::from_seconds(self.config.launch.default_timeout_seconds, None);
        let mut adopted = Vec::new();
        for entry in entries {
            // A launch the restart interrupted is adopted too: nothing is left to finish it, so
            // its owner may destroy it and the reaper ends it when its lifetime runs out, which
            // is what rolls it back.
            let (Some(id), Some(tenant)) = (
                SandboxId::from_instance_id(entry.instance_id()),
                entry
                    .name()
                    .and_then(|name| name.as_str().strip_prefix(TENANT_LABEL_PREFIX)),
            ) else {
                continue;
            };
            if self.sandboxes.holds(&id) {
                continue;
            }
            let owner = Owner {
                tenant_id: tenant.to_owned(),
                key_id: None,
                project_id: None,
                scope_id: None,
                created: Instant::now(),
                slot: self.keys.counter(tenant),
            };
            // Nothing has asked its host yet, so its record says it may be windowed from the
            // moment it can be addressed: this pass can run while the runner serves.
            let unasked = || self.windows.maybe_windowed(&id);
            if self.sandboxes.recover(id.clone(), owner, lifetime, unasked) {
                // Whoever was ending it is gone, and nothing may start on it any more. It is
                // overdue, so the reaper's next sweep finishes its end, or its owner's destroy. One
                // somebody is still ending keeps its lifetime and is left to them: a destroy sent
                // now would take a suspension's record from it, or replace a finished stop.
                if interrupted.contains(entry.instance_id()) {
                    self.sandboxes.fall_due(&id);
                }
                adopted.push(id);
            }
        }
        self.sandboxes.prune_ledger(&owed);
        // A restart loses every window's timer, so each adopted sandbox is told to deny: a window
        // that was open is closed, and one that holds none answers that it has nothing to change.
        // This waits for the hosts for a bounded time in all; the rest are asked while it serves.
        self.close_recovered_windows(&adopted).await;
        // The checkpoint index died with the previous process too, and is read back from what
        // each adopted sandbox has published.
        self.recover_checkpoints(&adopted).await;
        eprintln!("soma-api: runner recovered {} sandboxes", adopted.len());
        true
    }
}
