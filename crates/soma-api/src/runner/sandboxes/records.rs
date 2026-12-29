//! One sandbox's record: the phase it is in, and the little that may happen to a record.
//!
//! Beside this module is the collection that holds these. What is here is the type itself, the
//! guard a call takes while it uses a sandbox, and the three operations that only ever move a
//! record or take it away; they are together because they all read the same fields, and apart
//! from the collection because the collection is about serving calls, not about a record.

use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use soma::OciImage;

use crate::runner::{
    idle::Clock,
    ids::SandboxId,
    journal::ExpireReason,
    owner::{LaunchFailure, Owner},
    starting::Starting,
};

use super::Sandboxes;

/// One call holding a sandbox (see [`Sandboxes::hold`]); dropping it lets the sweep back in.
pub struct Held {
    pub(super) sandboxes: Arc<Sandboxes>,
    pub(super) id: SandboxId,
    pub owner: Owner,
}

impl Drop for Held {
    fn drop(&mut self) {
        if let Some(record) = self.sandboxes.lock().get_mut(&self.id) {
            record.in_flight = record.in_flight.saturating_sub(1);
            record.clock.touch(Instant::now());
        }
    }
}

/// How long a destroyed sandbox is remembered, so a repeated destroy answers as the first did.
pub const TOMBSTONE_RETENTION: Duration = Duration::from_mins(10);

#[derive(Clone, Debug)]
pub(super) enum Phase {
    /// Reserved by a create that has not finished.
    Creating,
    /// A create answered `201` before its launch finished; the launch is still in flight, and
    /// every call on this sandbox waits for it before it proceeds.
    Starting(Starting),
    Ready,
    /// One command is in flight.
    Busy,
    /// A destroy has claimed it, a caller's or the reaper's, and nothing else may start on it. A
    /// destroy that did not happen gives it back as `Ready`.
    Ending,
    /// A launch that failed after its create had answered. The sandbox was never created, so no
    /// call on it can proceed; the record is kept for as long as a destroyed one so the create's
    /// own failure stays readable instead of becoming a `404` that hides it.
    Failed {
        failure: LaunchFailure,
        at: Instant,
    },
    Destroyed {
        at: Instant,
    },
}

impl Phase {
    /// Whether this record is a sandbox the host holds and can still be commanded.
    ///
    /// A sandbox whose launch is still in flight is one of those: it holds a machine, a tenant
    /// slot and an id, and every call on it waits for it rather than being turned away.
    pub(super) const fn live(&self) -> bool {
        matches!(
            self,
            Self::Creating | Self::Starting(_) | Self::Ready | Self::Busy | Self::Ending
        )
    }
}

#[derive(Clone, Debug)]
pub(super) struct Record {
    pub(super) owner: Owner,
    pub(super) clock: Clock,
    pub(super) phase: Phase,
    /// Calls that hold the sandbox without its lifecycle slot (inspect, files, terminal).
    /// They overlap freely with each other and with a command; the sweep waits for all.
    pub(super) in_flight: u32,
    /// Whether a pause, a resume or a resize of it was journaled, and so every later one has to be.
    pub(super) journaled: bool,
    /// Recovered with no ledger entry, so its tenant's lifetime cap is still to be applied.
    pub(super) uncapped: bool,
    /// Reserved by a restore of a sandbox this runner had no record of and the ledger had an entry
    /// for, which is not touched before the restore has succeeded.
    pub(super) readmitted: bool,
    /// The image its machine was launched from; `None` for one recovered after a restart,
    /// whose durable record holds what the image resolved to and not the image.
    pub(super) image: Option<OciImage>,
    /// The turn an append to one of its files takes (see [`Sandboxes::appends`]).
    appends: Arc<tokio::sync::Mutex<()>>,
    /// The turn a journaled change of its state takes (see [`Sandboxes::transitions`]).
    transitions: Arc<Mutex<()>>,
}

impl Record {
    pub(super) fn new(owner: Owner, clock: Clock, phase: Phase) -> Self {
        Self {
            owner,
            clock,
            phase,
            in_flight: 0,
            journaled: false,
            uncapped: false,
            readmitted: false,
            image: None,
            appends: Arc::default(),
            transitions: Arc::default(),
        }
    }
}

impl Sandboxes {
    /// Whether a machine a restore just built still has a record that will end it. A destroy that
    /// has only claimed the sandbox does: it waits for its turn, and ends this machine.
    pub(in crate::runner) fn stands(&self, id: &SandboxId) -> bool {
        self.if_stands(id, || ()).is_some()
    }

    /// Does `act` if the sandbox still stands, and keeps its end from being recorded meanwhile.
    pub(in crate::runner) fn if_stands<R>(
        &self,
        id: &SandboxId,
        act: impl FnOnce() -> R,
    ) -> Option<R> {
        let records = self.lock();
        let record = records.get(id)?;
        (!matches!(record.phase, Phase::Destroyed { .. })).then(act)
    }

    /// Records the image a sandbox's machine was launched from.
    pub(in crate::runner) fn launched_from(&self, id: &SandboxId, image: OciImage) {
        if let Some(record) = self.lock().get_mut(id) {
            record.image = Some(image);
        }
    }

    /// The turn one append at a time takes at a sandbox's files; a sandbox with no record is one
    /// no append reaches.
    pub(in crate::runner) fn appends(&self, id: &SandboxId) -> Arc<tokio::sync::Mutex<()>> {
        self.lock()
            .get(id)
            .map(|record| Arc::clone(&record.appends))
            .unwrap_or_default()
    }

    /// The turn one pause, resume or resize at a time takes at a sandbox, so that their journal
    /// lines stand in the order in which the machine did them.
    pub(in crate::runner) fn transitions(&self, id: &SandboxId) -> Arc<Mutex<()>> {
        self.lock()
            .get(id)
            .map(|record| Arc::clone(&record.transitions))
            .unwrap_or_default()
    }

    /// Whether the journal has a pause, a resume or a resize of a sandbox.
    pub(in crate::runner) fn is_journaled(&self, id: &SandboxId) -> bool {
        self.lock().get(id).is_some_and(|record| record.journaled)
    }

    /// Records that the journal gets such a line, in the ledger as well: a runner restarted while
    /// the sandbox is paused still owes the line of its resume.
    pub(in crate::runner) fn set_journaled(&self, id: &SandboxId) {
        let first = self
            .lock()
            .get_mut(id)
            .is_some_and(|record| !std::mem::replace(&mut record.journaled, true));
        if first {
            self.settle(id);
        }
    }

    /// The image a sandbox's machine was launched from, when this process launched it.
    pub(in crate::runner) fn image_of(&self, id: &SandboxId) -> Option<OciImage> {
        self.lock().get(id).and_then(|record| record.image.clone())
    }

    /// Records that a sandbox is gone, giving its tenant slot back exactly once.
    ///
    /// A failed launch has already given the slot back, so its tombstone is only re-dated here:
    /// the slot is returned once per sandbox however many of these run.
    pub fn destroyed(&self, id: &SandboxId, at: Instant) {
        {
            let mut records = self.lock();
            let Some(record) = records
                .get_mut(id)
                .filter(|record| !matches!(record.phase, Phase::Destroyed { .. }))
            else {
                return;
            };
            let failed = matches!(record.phase, Phase::Failed { .. });
            record.phase = Phase::Destroyed { at };
            if !failed {
                record.owner.give_back_slot();
            }
        }
        self.settle(id);
    }

    /// Claims every ready sandbox whose tenant `reap_reason` names, or whose lifetime has run
    /// out, for the reaper to destroy (contract C7), with the reason it is ending.
    ///
    /// A call that holds a sandbox keeps it from ending for being idle, and from nothing else: a
    /// tenant that may no longer hold sandboxes, and a deadline no activity can move, end it
    /// under whatever is still reading from it. Otherwise a reader that stopped reading without
    /// closing its connection would keep a sandbox past every limit its tenant has.
    ///
    /// A command is not such a call. It has the sandbox's one lifecycle slot, a destroy cannot
    /// run beside it, and so a sandbox under a command is not claimed here whatever its
    /// deadline: it is claimed by the first sweep after the command ends, and no further command
    /// starts on it in between ([`Sandboxes::begin_command`]).
    ///
    /// Nothing starts on a claimed sandbox, and nothing extends it
    /// ([`super::Unavailable::Ending`]).
    pub fn claim_expired(
        &self,
        now: Instant,
        reap_reason: impl Fn(&str) -> Option<ExpireReason>,
    ) -> Vec<(SandboxId, Owner, ExpireReason)> {
        self.claim_expired_if(now, reap_reason, |_, _| true)
    }

    /// [`Self::claim_expired`], of the sandboxes `now_ends` agrees to, given the id and the tenant
    /// of each. The reaper ends a few at a time, and one that has to wait for that stays as it is.
    pub(in crate::runner) fn claim_expired_if(
        &self,
        now: Instant,
        reap_reason: impl Fn(&str) -> Option<ExpireReason>,
        mut now_ends: impl FnMut(&SandboxId, &str) -> bool,
    ) -> Vec<(SandboxId, Owner, ExpireReason)> {
        let mut records = self.lock();
        let mut expired = Vec::new();
        for (id, record) in records.iter_mut() {
            if !matches!(record.phase, Phase::Ready) {
                continue;
            }
            let held = record.in_flight > 0;
            let reason = reap_reason(&record.owner.tenant_id).or_else(|| {
                let ended = record.clock.hard_expired(now) || (!held && record.clock.expired(now));
                ended.then_some(ExpireReason::Timeout)
            });
            if let Some(reason) = reason
                && now_ends(id, &record.owner.tenant_id)
            {
                record.phase = Phase::Ending;
                expired.push((id.clone(), record.owner.clone(), reason));
            }
        }
        expired
    }

    /// Records activity on a live sandbox, restarting its idle timer. A tunnel's traffic calls
    /// this so a browser session that moves bytes is not reaped for being idle.
    pub fn touch(&self, id: &SandboxId) {
        if let Some(record) = self.lock().get_mut(id)
            && matches!(record.phase, Phase::Ready | Phase::Busy)
        {
            record.clock.touch(Instant::now());
        }
    }

    /// Forgets the records kept only so a later call can read what happened to them: a destroyed
    /// sandbox, and a launch that failed after its create had already answered.
    pub fn sweep(&self, now: Instant) {
        self.lock().retain(|_, record| match record.phase {
            Phase::Destroyed { at } | Phase::Failed { at, .. } => {
                now.saturating_duration_since(at) < TOMBSTONE_RETENTION
            }
            _ => true,
        });
    }
}
