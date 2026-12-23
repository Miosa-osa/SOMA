use std::{
    collections::HashMap,
    sync::{Mutex, atomic::Ordering},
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

pub use records::{Held, TOMBSTONE_RETENTION};
use records::{Phase, Record};
pub use reservation::Reservation;

/// The runner's own record of which tenant owns each sandbox on this host.
///
/// The facade does not scope sandboxes by tenant, so this is what stops one tenant commanding
/// another's sandbox. It also serializes lifecycle calls per sandbox, as the fast lane's route
/// table did: one command at a time, and no destroy under a running command.
#[derive(Debug, Default)]
pub struct Sandboxes {
    records: Mutex<HashMap<SandboxId, Record>>,
    /// Where each sandbox's lifetime is kept across a restart; `None` keeps nothing.
    ledger: Option<Ledger>,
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
            records: Mutex::default(),
            ledger: Some(ledger),
        }
    }

    /// Records a new sandbox for `owner`, whose tenant slot the caller has already taken.
    pub fn reserve(&self, id: SandboxId, owner: &Owner, lifetime: Lifetime) {
        let record = Record::new(
            owner.clone(),
            Clock::start(lifetime, owner.created),
            Phase::Creating,
        );
        // The entry is written under the lock that makes the record, as every entry is: a prune
        // then never sees one without the other, and so never removes an entry that is owed.
        let mut records = self.lock();
        self.remember(&id, &record);
        records.insert(id, record);
    }

    /// Reserves an existing durable identity after the authenticated owner takes a slot.
    /// Returns false if another request already established its registry entry.
    pub(in crate::runner) fn reserve_restore(
        &self,
        id: SandboxId,
        owner: Owner,
        lifetime: Lifetime,
    ) -> bool {
        let clock = Clock::start(lifetime, owner.created);
        let mut records = self.lock();
        if records.contains_key(&id) {
            return false;
        }
        let record = Record::new(owner, clock, Phase::Creating);
        self.remember(&id, &record);
        records.insert(id, record);
        true
    }

    /// Records whether a live sandbox is paused in-place.
    pub fn set_paused(&self, id: &SandboxId, paused: bool) {
        if let Some(record) = self.lock().get_mut(id) {
            record.paused = paused;
        }
    }

    /// Marks a reserved sandbox as created and ready for commands.
    pub fn confirm(&self, id: &SandboxId) {
        if let Some(record) = self.lock().get_mut(id) {
            record.phase = Phase::Ready;
        }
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
        if let Some(record) = self.lock().get_mut(id)
            && matches!(record.phase, Phase::Creating | Phase::Starting(_))
        {
            record.phase = Phase::Failed {
                failure,
                at: Instant::now(),
            };
            record.owner.give_back_slot();
            self.forget(id);
        }
    }

    /// Forgets a reservation whose create failed, giving its tenant slot back.
    pub fn abandon(&self, id: &SandboxId) {
        if let Some(record) = self.lock().remove(id) {
            record.owner.give_back_slot();
            self.forget(id);
        }
    }

    /// Holds a sandbox the caller owns for one inspect, file or terminal call until the
    /// guard drops: a counter, not the exclusive Busy phase, so such calls still overlap with
    /// each other and with a command. It keeps the sweep away; its end restarts the timer.
    ///
    /// # Errors
    ///
    /// Returns why the sandbox cannot be addressed.
    pub fn hold<'a>(
        &self,
        id: &SandboxId,
        caller: impl Into<Caller<'a>>,
    ) -> Result<Held<'_>, Unavailable> {
        let caller = caller.into();
        let mut records = self.lock();
        let record = records
            .get_mut(id)
            .filter(|record| caller.owns(&record.owner))
            .ok_or(Unavailable::NotFound)?;
        match record.phase {
            Phase::Ready | Phase::Busy => {
                record.clock.touch(Instant::now());
                record.in_flight += 1;
                Ok(Held {
                    sandboxes: self,
                    id: id.clone(),
                    owner: record.owner.clone(),
                })
            }
            // Both are the same answer: a sandbox a create has not finished is not one this
            // caller may address. A call on a sandbox whose launch is still in flight waits for
            // it before it gets here ([`Super::in_flight`]).
            Phase::Creating | Phase::Starting(_) => Err(Unavailable::NotFound),
            Phase::Failed { failure, .. } => Err(Unavailable::LaunchFailed(failure)),
            Phase::Destroyed { at } => Err(Unavailable::Destroyed(
                record.owner.clone(),
                at.saturating_duration_since(record.owner.created),
            )),
        }
    }

    /// Starts one command on a sandbox the caller owns.
    ///
    /// # Errors
    ///
    /// Returns why the command cannot start.
    pub fn begin_command<'a>(
        &self,
        id: &SandboxId,
        caller: impl Into<Caller<'a>>,
    ) -> Result<Owner, Unavailable> {
        self.begin(id, caller.into())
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
        self.begin(id, caller.into())
    }

    fn begin(&self, id: &SandboxId, caller: Caller<'_>) -> Result<Owner, Unavailable> {
        let mut records = self.lock();
        let record = records
            .get_mut(id)
            .filter(|record| caller.owns(&record.owner))
            .ok_or(Unavailable::NotFound)?;
        match record.phase {
            Phase::Ready => {
                record.phase = Phase::Busy;
                record.clock.touch(Instant::now());
                Ok(record.owner.clone())
            }
            Phase::Busy => Err(Unavailable::Busy),
            Phase::Creating | Phase::Starting(_) => Err(Unavailable::NotFound),
            Phase::Failed { failure, .. } => Err(Unavailable::LaunchFailed(failure)),
            Phase::Destroyed { at } => Err(Unavailable::Destroyed(
                record.owner.clone(),
                at.saturating_duration_since(record.owner.created),
            )),
        }
    }

    /// Ends a command, or a destroy that did not happen, leaving the sandbox ready.
    pub fn release(&self, id: &SandboxId) {
        if let Some(record) = self.lock().get_mut(id)
            && matches!(record.phase, Phase::Busy)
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
#[path = "sandboxes_tests.rs"]
mod tests;
