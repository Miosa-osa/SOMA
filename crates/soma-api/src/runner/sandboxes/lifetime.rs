//! Extend, recover, list and count the sandboxes this runner holds.

use super::{
    Caller, Clock, Duration, HashMap, HashSet, Instant, Lifetime, Moment, Ordering, Owner, Phase,
    Record, SandboxId, Sandboxes, Saved, Starting, Unavailable,
};
use crate::runner::principal::Placement;

/// Where a sandbox stands for one caller, whatever phase its record is in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reach {
    /// This runner holds no record of it. Whether the caller may touch it is then a question for
    /// the state store's tenant label, which is all that is left to ask.
    Unrecorded,
    /// The caller may address it; with where it is recorded.
    Within(Placement),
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
            Some(record) if caller.owns(&record.owner) => Reach::Within(record.owner.placement()),
            Some(_) => Reach::Outside,
        }
    }

    /// Replaces the idle timeout of a sandbox the caller owns and resets its timer.
    ///
    /// Returns when it now ends, or `None` if nothing will end it.
    ///
    /// # Errors
    ///
    /// Returns why the sandbox cannot be addressed. A hard deadline that has passed is not
    /// moved: the sandbox would have ended at it had no command been running, and an extend
    /// that revived it would turn a sandbox that answers "not found" back into one that serves.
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
        let now = Instant::now();
        match record.phase {
            Phase::Ready | Phase::Busy | Phase::Ending if record.clock.hard_expired(now) => {
                Err(Unavailable::Overdue)
            }
            Phase::Ready | Phase::Busy => {
                record.clock.extend(idle, now);
                let deadline = record.clock.deadline();
                drop(records);
                self.settle(id);
                Ok(deadline)
            }
            Phase::Ending => Err(Unavailable::Ending),
            Phase::Creating | Phase::Starting(_) => Err(Unavailable::NotFound),
            Phase::Failed { failure, .. } => Err(Unavailable::LaunchFailed(failure)),
            Phase::Destroyed { at } => Err(Unavailable::Destroyed(
                Box::new(record.owner.clone()),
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
    ///
    /// An id a create of this process reserved is never adopted. Such a sandbox is either still
    /// recorded, or its create gave it up and its machine is being taken down: a recovery that
    /// runs while the runner serves can find that machine in a listing taken a moment earlier,
    /// and adopting it would count a sandbox that does not exist against its tenant.
    ///
    /// Returns whether it was adopted. `adopting` runs only then, and under the table's lock, so
    /// what it records elsewhere is there before any call can address the sandbox, and nothing
    /// that asks this table about it finds it missing meanwhile. It must not call back in here.
    pub fn recover(
        &self,
        id: SandboxId,
        owner: Owner,
        lifetime: Lifetime,
        adopting: impl FnOnce(),
    ) -> bool {
        if self.minted_here(&id) {
            return false;
        }
        let saved = self
            .ledger
            .as_ref()
            .and_then(|ledger| ledger.load(&id))
            .filter(|saved| saved.tenant_id == owner.tenant_id);
        let unrecorded = saved.is_none();
        let settled = unrecorded.then(|| id.clone());
        let mut records = self.lock();
        if self.is_stray(&id) {
            return false;
        }
        let std::collections::hash_map::Entry::Vacant(vacant) = records.entry(id) else {
            return false;
        };
        let record = if let Some(saved) = saved {
            let (created, clock) = saved.resume(Moment::now());
            let owner = Owner {
                key_id: saved.key_id,
                project_id: saved.project_id,
                scope_id: saved.scope_id,
                created,
                ..owner
            };
            let mut record = Record::new(owner, clock, Phase::Ready);
            record.uncapped = saved.cap_pending;
            record.journaled = saved.journaled;
            record
        } else {
            let clock = Clock::start(lifetime, owner.created);
            let mut record = Record::new(owner, clock, Phase::Ready);
            record.uncapped = true;
            record
        };
        record.owner.slot.fetch_add(1, Ordering::AcqRel);
        adopting();
        vacant.insert(record);
        drop(records);
        if let Some(id) = settled {
            self.settle(&id);
        }
        true
    }

    /// Moves the hard deadline of a sandbox to now: only a destroy is taken for it from here on,
    /// and every sweep tries to end it until one has.
    pub(in crate::runner) fn fall_due(&self, id: &SandboxId) {
        if let Some(record) = self.lock().get_mut(id) {
            record.clock.fall_due(Instant::now());
        }
        self.settle(id);
    }

    /// Whether `id` may be a sandbox of the previous run that is still to be recovered.
    ///
    /// Recorded for a restore first, it would be passed over by the recovery, which has its key,
    /// project and lifetime from the ledger.
    pub(in crate::runner) fn awaits_recovery(&self, id: &SandboxId) -> bool {
        self.recovering.load(Ordering::Acquire) && !self.holds(id)
    }

    /// Gives every sandbox recovered without a ledger entry its tenant's lifetime cap, counted
    /// from its first recovery because its true age is not known.
    ///
    /// `max_lifetime` answers `None` while the tenant's policy has not arrived, and the sandbox
    /// keeps waiting; `Some(None)` is a tenant with no cap.
    pub fn cap_unrecorded(&self, max_lifetime: impl Fn(&str) -> Option<Option<Duration>>) {
        let mut capped = Vec::new();
        for (id, record) in self.lock().iter_mut().filter(|(_, record)| record.uncapped) {
            let Some(cap) = max_lifetime(&record.owner.tenant_id) else {
                continue;
            };
            record.uncapped = false;
            // A cap too long to be a moment on this clock is one that never comes.
            if let Some(deadline) = cap.and_then(|cap| record.owner.created.checked_add(cap)) {
                record.clock.cap(deadline);
            }
            capped.push(id.clone());
        }
        // Settled either way: the entry stops saying a cap is owed.
        for id in &capped {
            self.settle(id);
        }
    }

    /// Removes the ledger entries of sandboxes this registry does not hold and `owed` does not
    /// name.
    ///
    /// `owed` is the sandboxes the state store still has but a recovery could not adopt: a
    /// record it could not read. Their entries are kept, because the start that can read them
    /// again needs the deadline, key and project they hold.
    pub fn prune_ledger(&self, owed: &HashSet<SandboxId>) {
        if let Some(ledger) = &self.ledger {
            ledger.prune(|id| owed.contains(id) || self.lock().contains_key(id));
        }
    }

    /// Brings the ledger's entry for `id` in line with its record as it stands now: an entry for
    /// a sandbox the host holds, none for one that ended or was never created.
    ///
    /// It is called after the registry's lock is released, never under it: the write is a file
    /// operation, and every call on every sandbox of this runner takes that lock.
    pub(super) fn settle(&self, id: &SandboxId) {
        if let Some(ledger) = &self.ledger {
            ledger.settle(id, || {
                let records = self.lock();
                let record = records.get(id).filter(|record| record.phase.live())?;
                let (owner, clock) = (&record.owner, &record.clock);
                let mut saved = Saved::of(owner, clock, record.uncapped, Moment::now());
                saved.journaled = record.journaled;
                Some(saved)
            });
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
                Box::new(record.owner.clone()),
                at.saturating_duration_since(record.owner.created),
            )),
            Phase::Creating | Phase::Ready | Phase::Busy | Phase::Ending => Ok(None),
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
                        Phase::Starting(_) | Phase::Ready | Phase::Busy | Phase::Ending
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
