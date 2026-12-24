//! Who owns a sandbox on this runner, and why a call on one cannot start.

use std::{
    sync::{
        Arc,
        atomic::{AtomicI64, Ordering},
    },
    time::{Duration, Instant},
};

use crate::runner::principal::{Placement, Principal, Projects};

/// Who a sandbox belongs to, as the runner recorded it at create.
#[derive(Clone, Debug)]
pub struct Owner {
    pub tenant_id: String,
    /// The creating key; absent for a sandbox recovered from the state store after a restart.
    pub key_id: Option<String>,
    /// The project the create named, which is what the journal carries.
    pub project_id: Option<String>,
    /// The entry of the creating key's scope a create that named no project was placed in. It
    /// confines the sandbox and is never journaled: it need not be a project.
    pub scope_id: Option<String>,
    pub created: Instant,
    /// The tenant's live sandbox counter; the sandbox gives its slot back when it ends.
    pub slot: Arc<AtomicI64>,
}

impl PartialEq for Owner {
    fn eq(&self, other: &Self) -> bool {
        self.tenant_id == other.tenant_id
            && self.key_id == other.key_id
            && self.project_id == other.project_id
            && self.scope_id == other.scope_id
            && self.created == other.created
    }
}

impl Eq for Owner {}

impl Owner {
    /// The scope entry the sandbox is in: the project it named, else the entry it was placed in.
    #[must_use]
    pub fn scope(&self) -> Option<&str> {
        self.project_id.as_deref().or(self.scope_id.as_deref())
    }

    /// Where the sandbox is recorded, for what is made from its state and lives beside it.
    #[must_use]
    pub fn placement(&self) -> Placement {
        Placement {
            project_id: self.project_id.clone(),
            scope_id: self.scope_id.clone(),
        }
    }

    pub(crate) fn give_back_slot(&self) {
        self.slot.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Who is asking for a sandbox: a tenant, and the key that asks.
///
/// A sandbox answers only to its own tenant, and within the tenant only to a key whose scope
/// covers the entry the sandbox is in: the project its create named, or the entry of its maker's
/// scope it was placed in. A sandbox in no entry is outside every scoped key, with one exception:
/// the key that created it. That exception keeps a sandbox made before creates were placed
/// reachable by its maker; a scoped key's create has been placed in its scope ever since.
#[derive(Clone, Copy, Debug)]
pub struct Caller<'a> {
    tenant_id: &'a str,
    key: Option<(&'a str, &'a Projects)>,
}

impl Caller<'_> {
    /// Whether this caller may address the sandbox `owner` owns.
    #[must_use]
    pub fn owns(&self, owner: &Owner) -> bool {
        owner.tenant_id == self.tenant_id
            && self.key.is_none_or(|(key_id, projects)| {
                projects.reaches(owner.scope())
                    || (owner.scope().is_none() && owner.key_id.as_deref() == Some(key_id))
            })
    }
}

/// The runner itself asking on a tenant's behalf, with no key in hand: every project.
impl<'a> From<&'a str> for Caller<'a> {
    fn from(tenant_id: &'a str) -> Self {
        Self {
            tenant_id,
            key: None,
        }
    }
}

impl<'a> From<&'a Principal> for Caller<'a> {
    fn from(principal: &'a Principal) -> Self {
        Self {
            tenant_id: &principal.key.tenant_id,
            key: Some((&principal.key.key_id, &principal.key.projects)),
        }
    }
}

/// Why a lifecycle call on an existing sandbox cannot start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Unavailable {
    /// Not here, not this caller's, or still being created: all answer 404 alike, so a caller
    /// learns nothing about sandboxes it does not own.
    NotFound,
    /// Recorded, the caller's, and past its hard deadline: the reaper has not reached it yet.
    /// A caller is answered as for [`Self::NotFound`]; it is kept apart because the record is
    /// still here, so a restore or a fork must not take the sandbox for one this runner lost.
    Overdue,
    /// A command is running on it.
    Busy,
    /// A destroy has claimed it, a caller's or the reaper's. It is refused as busy and not as
    /// gone, because a destroy that fails gives the sandbox back.
    Ending,
    /// Already destroyed: the owner, and how long the sandbox lived. The owner is boxed so that a
    /// refusal stays small enough to return by value.
    Destroyed(Box<Owner>, Duration),
    /// The launch this sandbox was answered for failed, so the sandbox was never created.
    LaunchFailed(LaunchFailure),
}

/// A launch that failed after its create had already answered.
///
/// A synchronous create reports its own failure; a create that answered early has already sent
/// its `201`, so the launch's failure is filed against the sandbox and the next call about it
/// reads the answer the synchronous create would have given. The two cases are kept apart
/// because they are a different status: a launch the engine refused is `503`, and a launch that
/// could not take a facade lease is the `429` every other call at this runner's admission cap
/// gets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LaunchFailure {
    /// The engine refused the launch, or it could not be completed. `code` is the engine's own
    /// stable one, for the operator's log rather than for the caller: the caller reads the
    /// create's `503`, exactly as it would have from a synchronous create.
    Unavailable { code: &'static str },
    /// No facade lease could be taken.
    Busy,
}
