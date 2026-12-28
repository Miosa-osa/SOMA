//! A create request's claim on the sandbox it reserved.

use std::sync::Arc;

use super::{
    Instant, Owner, SandboxId, Sandboxes, records::Phase, records::Record,
    records::TOMBSTONE_RETENTION,
};

/// The sandbox one create reserved, held until the launch it was reserved for has ended.
///
/// The tenant slot is taken before the launch and belongs to the sandbox once there is one, so
/// between those two moments it belongs to whoever has this: the request until its launch begins,
/// and then the launch, which goes on when its client leaves. A launch that failed or panicked
/// would otherwise leave the slot held by a record nothing will ever look at again, and the
/// tenant's share on this runner would shrink by one for the life of the process.
pub struct Reservation {
    sandboxes: Arc<Sandboxes>,
    id: SandboxId,
    /// Cleared the moment the record belongs to a launch rather than to this request.
    armed: bool,
}

impl Reservation {
    #[must_use]
    pub(in crate::runner) fn new(sandboxes: Arc<Sandboxes>, id: SandboxId) -> Self {
        Self {
            sandboxes,
            id,
            armed: true,
        }
    }

    /// Gives the slot back when the launch confirmed no sandbox, and says nothing in the log: the
    /// launch has said how it ended.
    pub(in crate::runner) fn end(mut self) {
        self.armed = false;
        self.sandboxes.abandon(&self.id);
    }

    /// The record belongs to the sandbox now - a launch holds it - so this request no longer
    /// owns it and must not give its slot back.
    pub(in crate::runner) fn disarm(&mut self) {
        self.armed = false;
    }

    /// Marks the reserved sandbox as created and ready for commands, by the launch that holds
    /// its reservation: a reservation leaves its record alone until it is dropped or confirmed.
    /// Answers whether the sandbox still has its record.
    pub(in crate::runner) fn confirm(mut self) -> bool {
        self.armed = !self.sandboxes.confirm(&self.id);
        !self.armed
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        if self.armed {
            self.sandboxes.abandon_reservation(&self.id);
        }
    }
}

/// The command a create runs on the machine it just built, until dropped.
pub struct Commanded {
    sandboxes: Arc<Sandboxes>,
    id: SandboxId,
}

impl Drop for Commanded {
    fn drop(&mut self) {
        self.sandboxes.release(&self.id);
    }
}

impl Sandboxes {
    /// Whether this host still holds any record for `id`, in any phase.
    ///
    /// The answer is old as soon as it is given. A launch learns whether its machine still has
    /// an owner from [`Self::confirm`], which makes it so in the same step.
    #[must_use]
    pub(in crate::runner) fn holds(&self, id: &SandboxId) -> bool {
        self.lock().contains_key(id)
    }

    /// Who owns the sandbox this runner records under `id`, for the runner's own work on it.
    ///
    /// No caller is checked here: it is for the sweeps and the recovery, which act for the
    /// runner, and never for deciding what a key may reach.
    #[must_use]
    pub(in crate::runner) fn owner_of(&self, id: &SandboxId) -> Option<Owner> {
        self.lock().get(id).map(|record| record.owner.clone())
    }

    /// Forgets a reservation no launch settled, giving its tenant slot back.
    ///
    /// A record that has moved on - handed to a launch, confirmed, failed, destroyed - belongs to
    /// whoever moved it, so this leaves it alone.
    pub(in crate::runner) fn abandon_reservation(&self, id: &SandboxId) {
        if let Some(record) = self.unreserve(id) {
            // The journal line of such a create says only that no sandbox was created, and a fork
            // or a restore has none. Say what it reached and how long it had run, so the next
            // incident is traceable rather than invisible.
            eprintln!(
                "soma-api: runner create {id} was abandoned before it settled; tenant={} key={} phase=creating elapsed_ms={}",
                record.owner.tenant_id,
                record.owner.key_id.as_deref().unwrap_or("-"),
                record.owner.created.elapsed().as_millis(),
            );
        }
    }

    /// Removes a record that is still only a reservation, giving its tenant slot back.
    pub(super) fn unreserve(&self, id: &SandboxId) -> Option<Record> {
        let mut records = self.lock();
        records
            .get(id)
            .filter(|record| matches!(record.phase, Phase::Creating))?;
        let removed = records.remove(id);
        drop(records);
        if let Some(record) = &removed {
            record.owner.give_back_slot();
            // What the ledger holds for a sandbox a restore did not bring back is not this
            // reservation's: the start that can adopt the sandbox is owed it.
            if !record.readmitted {
                self.settle(id);
            }
        }
        removed
    }

    /// Moves a record whose machine was just built on to `next`, if it is still waiting for one.
    ///
    /// Its idle timer starts here: nobody could use the sandbox while its machine was built.
    pub(super) fn launched(&self, id: &SandboxId, next: Phase) -> bool {
        let mut records = self.lock();
        let Some(record) = records
            .get_mut(id)
            .filter(|record| matches!(record.phase, Phase::Creating | Phase::Starting(_)))
        else {
            return false;
        };
        record.phase = next;
        record.clock.touch(Instant::now());
        let readmitted = record.readmitted;
        drop(records);
        if readmitted {
            self.settle(id);
        }
        true
    }

    /// Marks a reserved sandbox as created with a command already on it, as [`Self::confirm`]
    /// does, or answers nothing when its reservation is gone.
    ///
    /// Nothing else starts on the sandbox, and the reaper does not end it, until the command's
    /// guard is dropped, however that comes about.
    #[must_use = "a machine whose reservation is gone belongs to nobody"]
    pub(in crate::runner) fn confirm_commanded(
        self: &Arc<Self>,
        id: &SandboxId,
    ) -> Option<Commanded> {
        self.launched(id, Phase::Busy).then(|| Commanded {
            sandboxes: Arc::clone(self),
            id: id.clone(),
        })
    }

    /// Notes an id a create of this process has just reserved.
    ///
    /// A note is kept for as long as a tombstone is. That is far longer than the machine of a
    /// create that failed can stay in the state store after its record is gone, which is the
    /// only time the note is read.
    pub(super) fn mint(&self, id: &SandboxId, now: Instant) {
        let mut minted = self.minted();
        while minted
            .front()
            .is_some_and(|(at, _)| now.saturating_duration_since(*at) >= TOMBSTONE_RETENTION)
        {
            minted.pop_front();
        }
        minted.push_back((now, id.clone()));
    }

    /// Whether a create of this process reserved `id` lately.
    pub(super) fn minted_here(&self, id: &SandboxId) -> bool {
        self.minted().iter().any(|(_, minted)| minted == id)
    }

    fn minted(&self) -> std::sync::MutexGuard<'_, super::VecDeque<(Instant, SandboxId)>> {
        self.minted
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}
