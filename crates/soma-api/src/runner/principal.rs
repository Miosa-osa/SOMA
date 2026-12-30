use serde::Deserialize;

use crate::runner::feed::lenient_count;
pub use crate::runner::scopes::Scopes;
use std::{
    collections::HashSet,
    sync::{
        Arc,
        atomic::{AtomicI64, Ordering},
    },
};

/// One API key the control plane has published to this runner.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyRecord {
    pub key_id: String,
    pub tenant_id: String,
    pub user_id: Option<String>,
    pub projects: Projects,
    pub scopes: Scopes,
    pub rate_per_second: Option<u32>,
}

/// The projects a key may act in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Projects {
    All,
    Only(HashSet<String>),
}

/// Why a scoped key's create could not be placed in a project.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Misplaced {
    /// No project of the key's can hold the create: it named one outside the key's scope, or the
    /// scope is empty, so nothing it could name would be inside.
    Outside,
    /// The create named no project and the key's scope holds several, so naming one would work.
    Unnamed,
}

/// Where a create is recorded: what it is journaled under, and what confines it.
///
/// The two are kept apart because a scope entry is not always a project. The control plane feeds
/// a workspace-pinned key as a key scoped to its workspace, so the entry such a key's sandbox is
/// confined to is a workspace identifier, which must not be written where a project is read.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Placement {
    /// The project the caller named, which is all the journal and the usage it feeds carry.
    pub project_id: Option<String>,
    /// The entry of the creating key's scope that a create naming no project was placed in.
    pub scope_id: Option<String>,
}

impl Placement {
    /// The scope entry the sandbox is in: the project it named, else the entry it was placed in.
    #[must_use]
    pub fn scope(&self) -> Option<&str> {
        self.project_id.as_deref().or(self.scope_id.as_deref())
    }
}

impl Projects {
    /// Whether a sandbox recorded in `project` is inside this scope.
    ///
    /// A sandbox with no project is inside only an unscoped key: a scoped key is confined to its
    /// projects, and a sandbox that names none is in none of them.
    #[must_use]
    pub fn reaches(&self, project: Option<&str>) -> bool {
        match (self, project) {
            (Self::All, _) => true,
            (Self::Only(_), None) => false,
            (Self::Only(projects), Some(project)) => projects.contains(project),
        }
    }

    /// Where a create is recorded.
    ///
    /// An unscoped key's create is recorded where it says, or nowhere. A scoped key's create is
    /// always confined to one entry of its scope: the project it names, or the key's only entry
    /// when it names none, so that the sandbox stays inside the scope of the key that made it.
    /// Only a project the caller named is a `project_id`; the entry a create was placed in is its
    /// `scope_id`, and is never journaled.
    ///
    /// # Errors
    ///
    /// Returns why a scoped key's create has no entry of the key's scope to be recorded in.
    pub fn place(&self, requested: Option<String>) -> Result<Placement, Misplaced> {
        let named = |project_id| Placement {
            project_id,
            scope_id: None,
        };
        match (self, requested) {
            (Self::All, requested) => Ok(named(requested)),
            (Self::Only(projects), Some(project)) if projects.contains(&project) => {
                Ok(named(Some(project)))
            }
            (Self::Only(_), Some(_)) => Err(Misplaced::Outside),
            (Self::Only(projects), None) => {
                let mut all = projects.iter();
                match (all.next(), all.next()) {
                    (Some(only), None) => Ok(Placement {
                        project_id: None,
                        scope_id: Some(only.clone()),
                    }),
                    // A key scoped to nothing has no project it could name instead.
                    (None, _) => Err(Misplaced::Outside),
                    (Some(_), Some(_)) => Err(Misplaced::Unnamed),
                }
            }
        }
    }
}

/// One tenant's runner policy, as the feed publishes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TenantPolicy {
    pub soma: bool,
    pub suspended: bool,
    /// This runner's share of the tenant's concurrent sandboxes; `None` is unlimited.
    pub max_concurrent_share: Option<u32>,
    /// The idle timeout when a create names none; 0 is no idle timeout.
    pub default_timeout_seconds: Option<u64>,
    /// The hard cap on a sandbox's life, idle or not; `None` is no cap.
    pub max_lifetime_seconds: Option<u64>,
    pub plan: PlanLimits,
}

/// The most one sandbox may have under the tenant's plan, and the most checkpoints the tenant may
/// have asked for on one host; `None` is no limit, which is also what a control plane that does
/// not send them says.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct PlanLimits {
    #[serde(default, deserialize_with = "lenient_count")]
    pub max_cpu_count: Option<u64>,
    #[serde(default, deserialize_with = "lenient_count")]
    pub max_memory_mb: Option<u64>,
    #[serde(default, deserialize_with = "lenient_count")]
    pub max_checkpoints: Option<u64>,
    #[serde(default, deserialize_with = "lenient_count")]
    pub max_checkpoint_bytes: Option<u64>,
}

/// A tenant's policy joined with its live sandbox count on this runner.
///
/// The count is shared by every policy version of the tenant and survives snapshots, so a
/// policy change never forgets the sandboxes already running.
#[derive(Debug)]
pub struct Tenant {
    pub policy: TenantPolicy,
    live: Arc<AtomicI64>,
}

impl Tenant {
    #[must_use]
    pub const fn new(policy: TenantPolicy, live: Arc<AtomicI64>) -> Self {
        Self { policy, live }
    }

    /// Counts one more live sandbox if the tenant's share allows it.
    ///
    /// Lock-free: increment, and give the slot back when the share is exceeded. Two runners
    /// cannot see each other's counts, so the tenant-wide overshoot this allows is bounded by
    /// the control plane's split of the limit (contract C3).
    #[must_use]
    pub fn admit(&self) -> bool {
        let live = self.live.fetch_add(1, Ordering::AcqRel) + 1;
        let within = self
            .policy
            .max_concurrent_share
            .is_none_or(|share| live <= i64::from(share));
        if !within {
            self.live.fetch_sub(1, Ordering::AcqRel);
        }
        within
    }

    /// The counter a sandbox gives back when it ends.
    #[must_use]
    pub fn counter(&self) -> Arc<AtomicI64> {
        Arc::clone(&self.live)
    }

    #[must_use]
    pub fn live(&self) -> i64 {
        self.live.load(Ordering::Acquire)
    }
}

/// Why a caller was not admitted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// No `Bearer msk_` token, or a token the table does not hold (401).
    Unauthorized,
    /// The key is known but its tenant may not use the runner (403).
    Forbidden,
    /// No snapshot has ended since this runner started, so a key the table lacks cannot be
    /// judged yet (503, retryable). Read as unknown, a valid key would look revoked to its client
    /// (SOMA#154).
    NotLoaded,
}

/// The identity a request acts under once its key is accepted.
#[derive(Clone, Debug)]
pub struct Principal {
    pub key: Arc<KeyRecord>,
    pub tenant: Arc<Tenant>,
}

/// One key record joined with its tenant, so admission is a single hash lookup.
#[derive(Debug)]
pub struct Joined {
    pub key: Arc<KeyRecord>,
    /// `None` until the feed publishes the tenant's policy; such a key is refused.
    pub tenant: Option<Arc<Tenant>>,
}
