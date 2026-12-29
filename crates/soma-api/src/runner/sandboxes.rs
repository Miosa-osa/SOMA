use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

pub use crate::runner::owner::{Caller, LaunchFailure, Owner, Unavailable};
use crate::runner::{
    idle::{Clock, Lifetime},
    ids::SandboxId,
    ledger::{Ledger, Moment, Saved},
    starting::Starting,
};

mod records;
mod reservation;
mod strays;

pub use records::{Held, TOMBSTONE_RETENTION};
use records::{Phase, Record};
pub use reservation::{Commanded, Reservation};

/// The runner's own record of which tenant owns each sandbox on this host.
///
/// The facade does not scope sandboxes by tenant, so this is what stops one tenant commanding
/// another's sandbox. It also serializes lifecycle calls per sandbox, as the fast lane's route
/// table did: one command at a time, and no destroy under a running command.
#[derive(Debug, Default)]
pub struct Sandboxes {
    records: Mutex<HashMap<SandboxId, Record>>,
    /// Where each sandbox's lifetime is kept across a restart; `None` keeps nothing. No file of
    /// it is touched while `records` is locked: see [`Self::settle`].
    ledger: Option<Ledger>,
    /// The ids the creates of this process reserved lately, oldest first, with when. A recovery
    /// never adopts one: see [`Self::recover`].
    minted: Mutex<VecDeque<(Instant, SandboxId)>>,
    /// Machines still to be destroyed that have no record: see [`Self::left_running`].
    strays: Mutex<HashSet<SandboxId>>,
    /// Whether the runner serves with the sandboxes of its previous run still to be recovered.
    pub(in crate::runner) recovering: AtomicBool,
}

impl Sandboxes {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The same registry, with every sandbox's lifetime also kept in `ledger`.
    #[must_use]
    pub fn persisted(ledger: Ledger) -> Self {
        Self {
            ledger: Some(ledger),
            ..Self::default()
        }
    }

    /// Records a new sandbox for `owner`, whose tenant slot the caller has already taken.
    pub fn reserve(&self, id: SandboxId, owner: &Owner, lifetime: Lifetime) {
        let record = Record::new(
            owner.clone(),
            Clock::start(lifetime, owner.created),
            Phase::Creating,
        );
        self.mint(&id, Instant::now());
        // The record is made before its entry is settled, as every record is: a prune that finds
        // an entry with no record is then looking at one nothing owes.
        let settled = id.clone();
        self.lock().insert(id, record);
        self.settle(&settled);
    }

    /// Reserves an existing durable identity after the authenticated owner takes a slot.
    /// Returns false if another request already established its registry entry, or the machine
    /// of an ended one is still to be destroyed. A ledger
    /// entry it had stays until the restore is confirmed. One with none gets it here, as a create
    /// does, so a runner restarted meanwhile has its key, project and lifetime.
    pub(in crate::runner) fn reserve_restore(
        &self,
        id: SandboxId,
        owner: Owner,
        lifetime: Lifetime,
    ) -> bool {
        let clock = Clock::start(lifetime, owner.created);
        let entered = self.ledger.as_ref().is_some_and(|ledger| ledger.names(&id));
        let settled = (!entered).then(|| id.clone());
        let mut records = self.lock();
        if records.contains_key(&id) || self.is_stray(&id) {
            return false;
        }
        let mut record = Record::new(owner, clock, Phase::Creating);
        record.readmitted = entered;
        records.insert(id, record);
        drop(records);
        if let Some(id) = settled {
            self.settle(&id);
        }
        true
    }

    /// Records whether a live sandbox is paused in-place.
    pub fn set_paused(&self, id: &SandboxId, paused: bool) {
        if let Some(record) = self.lock().get_mut(id) {
            record.paused = paused;
        }
    }

    /// Marks a reserved sandbox as created and ready for commands, if it is still reserved.
    ///
    /// `false` is a launch that built a machine no record is waiting for, which whoever launched
    /// it has to take down. The look and the change are one step under the table's lock, so a
    /// reservation is either given up before it or no longer the request's to give up.
    #[must_use = "a machine whose reservation is gone belongs to nobody"]
    pub fn confirm(&self, id: &SandboxId) -> bool {
        self.launched(id, Phase::Ready)
    }

    /// Hands a reserved sandbox over to the launch a create has answered `201` for.
    ///
    /// From here the record holds the launch rather than the request that started it, so a call
    /// that arrives before the launch ends can wait for it and read what it reported.
    pub fn start_launch(&self, id: &SandboxId, launch: Starting) {
        if let Some(record) = self.lock().get_mut(id) {
            record.phase = Phase::Starting(launch);
        }
    }

    /// Records that the launch of a reserved sandbox failed, and gives its tenant slot back.
    ///
    /// This is the accounting a failed synchronous create does, at the same moment: the slot goes
    /// back as the launch is known to have failed rather than when someone reads about it. The
    /// record itself is kept as a tombstone, so the next call reads the create's own failure.
    pub fn fail_launch(&self, id: &SandboxId, failure: LaunchFailure) {
        {
            let mut records = self.lock();
            let Some(record) = records
                .get_mut(id)
                .filter(|record| matches!(record.phase, Phase::Creating | Phase::Starting(_)))
            else {
                return;
            };
            record.phase = Phase::Failed {
                failure,
                at: Instant::now(),
            };
            record.owner.give_back_slot();
        }
        self.settle(id);
    }

    /// Forgets a reservation whose create failed, giving its tenant slot back. A record that has
    /// moved on from its reservation has a machine, and stays.
    pub fn abandon(&self, id: &SandboxId) {
        let _forgotten = self.unreserve(id);
    }

    /// Holds a sandbox the caller owns for one inspect, file or terminal call until the
    /// guard drops: a counter, not the exclusive Busy phase, so such calls still overlap with
    /// each other and with a command. It keeps the sweep away; its end restarts the timer.
    /// A call that outlives its request is made on a backend that carries the guard
    /// ([`crate::runner::backend::Backend::holding`]).
    ///
    /// # Errors
    ///
    /// Returns why the sandbox cannot be addressed. One whose hard deadline has passed is not
    /// there to be held, whether or not the reaper has reached it yet
    /// ([`Unavailable::Overdue`]), and neither is one a destroy has claimed
    /// ([`Unavailable::Ending`]).
    pub fn hold<'a>(
        self: &Arc<Self>,
        id: &SandboxId,
        caller: impl Into<Caller<'a>>,
    ) -> Result<Held, Unavailable> {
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
                record.clock.touch(now);
                record.in_flight += 1;
                Ok(Held {
                    sandboxes: Arc::clone(self),
                    id: id.clone(),
                    owner: record.owner.clone(),
                })
            }
            Phase::Ending => Err(Unavailable::Ending),
            // Both are the same answer: a sandbox a create has not finished is not one this
            // caller may address. A call on a sandbox whose launch is still in flight waits for
            // it before it gets here ([`Super::in_flight`]).
            Phase::Creating | Phase::Starting(_) => Err(Unavailable::NotFound),
            Phase::Failed { failure, .. } => Err(Unavailable::LaunchFailed(failure)),
            Phase::Destroyed { at } => Err(Unavailable::Destroyed(
                Box::new(record.owner.clone()),
                at.saturating_duration_since(record.owner.created),
            )),
        }
    }

    /// Starts one command on a sandbox the caller owns.
    ///
    /// The reaper does not end a sandbox under a command, so a command is not started on one
    /// whose hard deadline has passed: otherwise commands run back to back would keep a sandbox
    /// past a deadline nothing moves once it has passed ([`Self::extend`] refuses it as well).
    /// The last command to start before the deadline runs to its own end, and the next sweep
    /// ends the sandbox.
    ///
    /// # Errors
    ///
    /// Returns why the command cannot start.
    pub fn begin_command<'a>(
        &self,
        id: &SandboxId,
        caller: impl Into<Caller<'a>>,
    ) -> Result<Owner, Unavailable> {
        self.begin(id, caller.into(), false)
    }

    /// Starts the destroy of a sandbox the caller owns.
    ///
    /// # Errors
    ///
    /// Returns why the destroy cannot start; [`Unavailable::Destroyed`] means it already
    /// happened and the caller answers as the first destroy did.
    pub fn begin_destroy<'a>(
        &self,
        id: &SandboxId,
        caller: impl Into<Caller<'a>>,
    ) -> Result<Owner, Unavailable> {
        self.begin(id, caller.into(), true)
    }

    fn begin(
        &self,
        id: &SandboxId,
        caller: Caller<'_>,
        ending: bool,
    ) -> Result<Owner, Unavailable> {
        let mut records = self.lock();
        let record = records
            .get_mut(id)
            .filter(|record| caller.owns(&record.owner))
            .ok_or(Unavailable::NotFound)?;
        let now = Instant::now();
        match record.phase {
            // Its owner may still destroy it; nothing else starts on it.
            Phase::Ready | Phase::Busy | Phase::Ending
                if !ending && record.clock.hard_expired(now) =>
            {
                Err(Unavailable::Overdue)
            }
            Phase::Ready => {
                record.phase = if ending { Phase::Ending } else { Phase::Busy };
                record.clock.touch(now);
                Ok(record.owner.clone())
            }
            Phase::Busy => Err(Unavailable::Busy),
            Phase::Ending => Err(Unavailable::Ending),
            Phase::Creating | Phase::Starting(_) => Err(Unavailable::NotFound),
            Phase::Failed { failure, .. } => Err(Unavailable::LaunchFailed(failure)),
            Phase::Destroyed { at } => Err(Unavailable::Destroyed(
                Box::new(record.owner.clone()),
                at.saturating_duration_since(record.owner.created),
            )),
        }
    }

    /// Ends a command, or a destroy that did not happen, leaving the sandbox ready.
    pub fn release(&self, id: &SandboxId) {
        if let Some(record) = self.lock().get_mut(id)
            && matches!(record.phase, Phase::Busy | Phase::Ending)
        {
            record.phase = Phase::Ready;
            // A command's end is activity too: a long command must not leave its sandbox
            // already idle when it returns.
            record.clock.touch(Instant::now());
        }
    }
}

mod lifetime;
pub use lifetime::Reach;
#[cfg(test)]
#[path = "sandboxes_limits_tests.rs"]
mod limits_tests;
#[cfg(test)]
#[path = "sandboxes_tests.rs"]
mod tests;
