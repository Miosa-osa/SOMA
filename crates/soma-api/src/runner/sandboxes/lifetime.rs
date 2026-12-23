//! Extend, recover, list and count the sandboxes this runner holds.

use super::{
    Caller, Clock, Duration, HashMap, Instant, Lifetime, Moment, Ordering, Owner, Phase, Record,
    SandboxId, Sandboxes, Saved, Starting, Unavailable,
};

/// Where a sandbox stands for one caller, whatever phase its record is in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reach {
    /// This runner holds no record of it. Whether the caller may touch it is then a question for
    /// the state store's tenant label, which is all that is left to ask.
    Unrecorded,
    /// The caller may address it; with the project it was created in.
    Within(Option<String>),
    /// It is recorded, and it is another tenant's or outside the caller's projects.
    Outside,
}

impl Sandboxes {
    /// Whether `caller` may address the sandbox this runner recorded as `id`.
    ///
    /// A call that reaches a sandbox without holding it - one that reads its durable state, such
    /// as a fork from it or the removal of its checkpoint - asks this first: the durable tenant
    /// label says nothing of projects, so on its own it would let a key scoped to one project
    /// read another's.
    #[must_use]
    pub fn reach<'a>(&self, id: &SandboxId, caller: impl Into<Caller<'a>>) -> Reach {
        let caller = caller.into();
        match self.lock().get(id) {
            None => Reach::Unrecorded,
            Some(record) if caller.owns(&record.owner) => {
                Reach::Within(record.owner.project_id.clone())
            }
            Some(_) => Reach::Outside,
        }
    }

    /// Replaces the idle timeout of a sandbox the caller owns and resets its timer.
    ///
    /// Returns when it now ends, or `None` if nothing will end it.
    ///
    /// # Errors
    ///
    /// Returns why the sandbox cannot be addressed.
    pub fn extend<'a>(
        &self,
        id: &SandboxId,
        caller: impl Into<Caller<'a>>,
        idle: Option<Duration>,
    ) -> Result<Option<Instant>, Unavailable> {
        let caller = caller.into();
        let mut records = self.lock();
        let record = records
            .get_mut(id)
            .filter(|record| caller.owns(&record.owner))
            .ok_or(Unavailable::NotFound)?;
        match record.phase {
            Phase::Ready | Phase::Busy => {
                record.clock.extend(idle, Instant::now());
                self.remember(id, record);
                Ok(record.clock.deadline())
            }
            Phase::Creating | Phase::Starting(_) => Err(Unavailable::NotFound),
            Phase::Failed { failure, .. } => Err(Unavailable::LaunchFailed(failure)),
            Phase::Destroyed { at } => Err(Unavailable::Destroyed(
                record.owner.clone(),
                at.saturating_duration_since(record.owner.created),
            )),
        }
    }

    /// Re-adopts a sandbox the state store still holds after a restart, counting it against
    /// its tenant.
    ///
    /// The lifetime it is owed comes from the ledger, with the key and project that created it
    /// and the moment it was created. `owner` and `lifetime` are what it gets when the ledger has
    /// no entry for it under this tenant: such a sandbox is marked as owing its tenant's cap,
    /// which [`Self::cap_unrecorded`] applies once the cap is known. The mark is kept in the
    /// entry written for it here, so a restart before the cap was known still owes it.
    pub fn recover(&self, id: SandboxId, owner: Owner, lifetime: Lifetime) {
        let mut records = self.lock();
        let std::collections::hash_map::Entry::Vacant(vacant) = records.entry(id) else {
            return;
        };
        let id = vacant.key();
        let saved = self
            .ledger
            .as_ref()
            .and_then(|ledger| ledger.load(id))
            .filter(|saved| saved.tenant_id == owner.tenant_id);
        let record = if let Some(saved) = saved {
            let (created, clock) = saved.resume(Moment::now());
            let owner = Owner {
                key_id: saved.key_id,
                project_id: saved.project_id,
                created,
                ..owner
            };
            let mut record = Record::new(owner, clock, Phase::Ready);
            record.uncapped = saved.cap_pending;
            record
        } else {
            let clock = Clock::start(lifetime, owner.created);
            let mut record = Record::new(owner, clock, Phase::Ready);
            record.uncapped = true;
            self.remember(id, &record);
            record
        };
        record.owner.slot.fetch_add(1, Ordering::AcqRel);
        vacant.insert(record);
    }

    /// Gives every sandbox recovered without a ledger entry its tenant's lifetime cap, counted
    /// from its first recovery because its true age is not known.
    ///
    /// `max_lifetime` answers `None` while the tenant's policy has not arrived, and the sandbox
    /// keeps waiting; `Some(None)` is a tenant with no cap.
    pub fn cap_unrecorded(&self, max_lifetime: impl Fn(&str) -> Option<Option<Duration>>) {
        for (id, record) in self.lock().iter_mut().filter(|(_, record)| record.uncapped) {
            let Some(cap) = max_lifetime(&record.owner.tenant_id) else {
                continue;
            };
            record.uncapped = false;
            if let Some(cap) = cap {
                record.clock.cap(record.owner.created + cap);
            }
            // Written either way: the entry stops saying a cap is owed.
            self.remember(id, record);
        }
    }

    /// Removes the ledger entries of sandboxes this registry does not hold.
    ///
    /// The registry is locked for the whole of it. Every entry is written under the same lock as
    /// its record is made, so no entry can appear between the look at the registry and the
    /// removal.
    pub fn prune_ledger(&self) {
        if let Some(ledger) = &self.ledger {
            let records = self.lock();
            ledger.prune(|id| records.contains_key(id));
        }
    }

    pub(super) fn remember(&self, id: &SandboxId, record: &Record) {
        if let Some(ledger) = &self.ledger {
            let saved = Saved::of(&record.owner, &record.clock, record.uncapped, Moment::now());
            ledger.save(id, &saved);
        }
    }

    pub(super) fn forget(&self, id: &SandboxId) {
        if let Some(ledger) = &self.ledger {
            ledger.forget(id);
        }
    }

    /// The in-flight launch of a sandbox the caller owns, if its create answered early.
    ///
    /// `Ok(None)` is a sandbox that is not starting: a call may go on and address it, and will
    /// read whatever state it is in. Anything else is why the call cannot go on at all, including
    /// a launch that has already failed, which is answered as the synchronous create would have
    /// answered it.
    ///
    /// # Errors
    ///
    /// Returns why the sandbox cannot be addressed.
    pub fn in_flight<'a>(
        &self,
        id: &SandboxId,
        caller: impl Into<Caller<'a>>,
    ) -> Result<Option<Starting>, Unavailable> {
        let caller = caller.into();
        let records = self.lock();
        let record = records
            .get(id)
            .filter(|record| caller.owns(&record.owner))
            .ok_or(Unavailable::NotFound)?;
        match &record.phase {
            Phase::Starting(launch) => Ok(Some(launch.clone())),
            Phase::Failed { failure, .. } => Err(Unavailable::LaunchFailed(*failure)),
            Phase::Destroyed { at } => Err(Unavailable::Destroyed(
                record.owner.clone(),
                at.saturating_duration_since(record.owner.created),
            )),
            Phase::Creating | Phase::Ready | Phase::Busy => Ok(None),
        }
    }

    /// The ids of the live sandboxes the caller owns, for a tenant-scoped listing.
    #[must_use]
    pub fn owned_by<'a>(&self, caller: impl Into<Caller<'a>>) -> Vec<SandboxId> {
        let caller = caller.into();
        self.lock()
            .iter()
            .filter(|(_, record)| {
                caller.owns(&record.owner)
                    && matches!(
                        record.phase,
                        Phase::Starting(_) | Phase::Ready | Phase::Busy
                    )
            })
            .map(|(id, _)| id.clone())
            .collect()
    }

    /// The number of sandboxes this host holds.
    ///
    /// A tombstone is not a sandbox: a destroyed one is gone, and one whose launch failed was
    /// never created. Its record is kept only so a later call can read why.
    #[must_use]
    pub fn live(&self) -> usize {
        self.lock()
            .values()
            .filter(|record| record.phase.live())
            .count()
    }

    pub(in crate::runner::sandboxes) fn lock(
        &self,
    ) -> std::sync::MutexGuard<'_, HashMap<SandboxId, Record>> {
        self.records
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}
