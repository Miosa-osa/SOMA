//! A create request's claim on the sandbox it reserved.

use std::sync::Arc;

use super::{Instant, Owner, SandboxId, Sandboxes, records::Phase, records::TOMBSTONE_RETENTION};

/// The sandbox one create reserved, held until the request that reserved it is done with it.
///
/// The tenant slot is taken before the launch and belongs to the sandbox once there is one, so
/// between those two moments it belongs to this request. A request that ends without settling -
/// a client that resets the stream mid-launch, a handler that is dropped, a panic - would
/// otherwise leave the slot held by a record nothing will ever look at again, and the tenant's
/// share on this runner would shrink by one for the life of the process.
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

    /// The record belongs to the sandbox now - a launch holds it - so this request no longer
    /// owns it and must not give its slot back.
    pub(in crate::runner) fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        if self.armed {
            self.sandboxes.abandon_reservation(&self.id);
        }
    }
}

impl Sandboxes {
    /// Whether this host still holds any record for `id`, in any phase.
    ///
    /// A launch that finishes after the request that asked for it has gone finds nothing here,
    /// which is how it knows that the machine it just built has no owner.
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

    /// Forgets a reservation the creating request still owns, giving its tenant slot back.
    ///
    /// A record that has moved on - handed to a launch, confirmed, failed, destroyed - belongs to
    /// whoever moved it, so this leaves it alone. It is called however a create request ends,
    /// including when the request is dropped rather than answered.
    pub(in crate::runner) fn abandon_reservation(&self, id: &SandboxId) {
        let mut records = self.lock();
        let reserved = records
            .get(id)
            .is_some_and(|record| matches!(record.phase, Phase::Creating));
        if !reserved {
            return;
        }
        let removed = records.remove(id);
        drop(records);
        if let Some(record) = removed {
            // An admitted create that never settled leaves no other trace: the journal is written
            // with the response, and this request never got one. Say what it reached and how long
            // it had run, so the next incident is traceable rather than invisible.
            eprintln!(
                "soma-api: runner create {id} was abandoned before it settled; tenant={} key={} phase=creating elapsed_ms={}",
                record.owner.tenant_id,
                record.owner.key_id.as_deref().unwrap_or("-"),
                record.owner.created.elapsed().as_millis(),
            );
            record.owner.give_back_slot();
            self.settle(id);
        }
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
