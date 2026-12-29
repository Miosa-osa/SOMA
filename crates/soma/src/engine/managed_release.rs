//! Releasing the durable records of Instances that ended (ADR 0055).
//!
//! A terminal record is written only after the machine's cleanup completed, so it owes the host
//! nothing, except that of a suspension whose release did not complete. The backend is asked for
//! that release again before such a record is judged, and it is kept until the backend confirms or
//! answers that it holds nothing of the Instance. The second is not proof that the release
//! finished: a backend that has forgotten what it could not release answers the same (ADR 0096).
//! What a record that owes nothing still holds is the evidence a repeated operation replays, and
//! that evidence is bounded by a retention rule the caller applies, because only the caller knows
//! how long a repeated request can still arrive. This module supplies the two halves such a rule needs: a
//! census of which records are terminal, and the release of one of them.
//!
//! A release removes a record only when it is terminal at the revision that was read, so a live
//! record, or one that moved since it was judged, is never taken.

use std::collections::BTreeMap;

use crate::{Backend, InstanceId, OperationKind, StateRevision, StateStore};

use super::{
    Engine, ManagedFailure,
    machine_state::{DurableMachine, DurablePhase, TerminalBasis},
    managed_list::is_unreadable_record,
    managed_state::store_failure,
    managed_termination::owed::owes_release,
};

/// What a release census found in the durable store.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TerminalCensus {
    records: usize,
    terminal: Vec<InstanceId>,
    revisions: BTreeMap<InstanceId, StateRevision>,
}

impl TerminalCensus {
    /// Builds a census, for a facade that keeps its records somewhere other than this engine.
    #[must_use]
    pub const fn new(records: usize, terminal: Vec<InstanceId>) -> Self {
        Self {
            records,
            terminal,
            revisions: BTreeMap::new(),
        }
    }

    /// States the revision a terminal record was read at.
    #[must_use]
    pub fn with_revision(mut self, instance_id: InstanceId, revision: StateRevision) -> Self {
        self.revisions.insert(instance_id, revision);
        self
    }

    /// The revision the Instance's terminal record was read at, when the census states one.
    ///
    /// An Instance that was launched and ended again has a later one, so a caller that remembers
    /// when it first saw a record terminal can tell the two ends apart.
    #[must_use]
    pub fn revision(&self, instance_id: &InstanceId) -> Option<StateRevision> {
        self.revisions.get(instance_id).copied()
    }

    /// Every record the store held, terminal or not, including one that could not be decoded.
    #[must_use]
    pub const fn records(&self) -> usize {
        self.records
    }

    /// The Instances whose record reached a terminal phase, in identity order.
    #[must_use]
    pub fn terminal(&self) -> &[InstanceId] {
        &self.terminal
    }

    /// Takes the terminal Instances out of the census.
    #[must_use]
    pub fn into_terminal(self) -> Vec<InstanceId> {
        self.terminal
    }
}

/// What one release did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MachineRelease {
    /// The terminal record was removed, and the identity now reads as absent.
    Released,
    /// No record exists, so there was nothing to remove.
    Absent,
    /// The record was kept because the Instance may still own resources or be recoverable.
    Kept,
}

impl<B: Backend, S: StateStore> Engine<B, S> {
    /// Counts the store's records and names the ones that reached a terminal phase.
    ///
    /// A record that cannot be decoded is counted and never named: nothing proves it terminal, so
    /// it stays for an operator rather than being removed on the strength of a guess.
    ///
    /// # Errors
    ///
    /// Returns a typed durable-store failure when the store cannot be enumerated, or a record
    /// cannot be read at all.
    pub fn terminal_census(&mut self) -> Result<TerminalCensus, ManagedFailure> {
        let mut identities = self.state.list().map_err(store_failure)?;
        identities.sort_by(|left, right| left.as_str().cmp(right.as_str()));
        let mut census = TerminalCensus::default();
        for instance_id in identities {
            let terminal = match self.load_machine(&instance_id) {
                Ok(Some(stored)) => matches!(stored.machine.phase, DurablePhase::Terminal { .. })
                    .then_some(stored.revision),
                // Released between the enumeration and this read, so it is not held any more.
                Ok(None) => continue,
                Err(ManagedFailure::StateStore(kind)) if is_unreadable_record(kind) => None,
                Err(failure) => return Err(failure),
            };
            census.records = census.records.saturating_add(1);
            if let Some(revision) = terminal {
                census.revisions.insert(instance_id.clone(), revision);
                census.terminal.push(instance_id);
            }
        }
        Ok(census)
    }

    /// Whether the store has any record of one Instance, whatever its phase.
    ///
    /// A record that cannot be decoded is there all the same.
    ///
    /// # Errors
    ///
    /// Returns a typed durable-store failure when the record cannot be read.
    pub fn has_record(&mut self, instance_id: &InstanceId) -> Result<bool, ManagedFailure> {
        let stored = self.state.load(instance_id).map_err(store_failure)?;
        Ok(stored.is_some())
    }

    /// Whether the store's record of one Instance still tells of a machine, running or stopped.
    ///
    /// A create that failed made none and a destroyed one is gone, so an identity whose record
    /// ended either way is free. The backend is not asked: a machine's host answers one caller at
    /// a time and could keep this one waiting for minutes.
    ///
    /// # Errors
    ///
    /// Returns a typed durable-store failure when the record cannot be read or decoded.
    pub fn holds_machine(&mut self, instance_id: &InstanceId) -> Result<bool, ManagedFailure> {
        Ok(self.load_machine(instance_id)?.is_some_and(|stored| {
            !matches!(
                stored.machine.phase,
                DurablePhase::Terminal {
                    operation: OperationKind::Launch | OperationKind::Destroy,
                    ..
                }
            )
        }))
    }

    /// Releases the durable record of one Instance that reached a terminal phase.
    ///
    /// After a release the identity reads as absent: an inspect, stop, or destroy answers
    /// `MachineNotFound`, and a repeated operation no longer replays its receipt.
    ///
    /// The record of a suspension that still owes the host its release is not released before the
    /// backend, asked again here, confirms it. This waits for that answer, and for nothing else: a
    /// record another operation holds is kept.
    ///
    /// # Errors
    ///
    /// Returns a typed durable-store failure. `Conflict` means the record changed between the
    /// read and the removal, and nothing was removed.
    pub fn release_machine(
        &mut self,
        instance_id: &InstanceId,
    ) -> Result<MachineRelease, ManagedFailure> {
        let mut stored = self.load_machine(instance_id)?;
        if stored
            .as_ref()
            .is_some_and(|stored| owes_release(&stored.machine.phase))
        {
            stored = self.settle_owed_release(instance_id)?;
        }
        let Some(stored) = stored else {
            return Ok(MachineRelease::Absent);
        };
        // However the Instance ended, its record and with it its owner are kept while it has
        // published checkpoints: once both are gone nobody can name them to discard them.
        if !ended_and_released(&stored.machine) || self.keeps_checkpoints(&stored.machine)? {
            return Ok(MachineRelease::Kept);
        }
        self.state
            .release(instance_id, stored.revision)
            .map_err(store_failure)?;
        Ok(MachineRelease::Released)
    }

    /// Whether a new create may replace the record at once: it is terminal, and no stop kept it
    /// for the checkpoints of its Instance.
    ///
    /// Checkpoints keep the record of an Instance that a suspension or a command ended only from
    /// being released. A create over it is not refused for them, because a resume may take the
    /// identity again and a lost sandbox is booted again under its own. If that create fails, the
    /// record it leaves keeps the owner in turn.
    pub(super) fn owes_nothing(
        &mut self,
        machine: &DurableMachine,
    ) -> Result<bool, ManagedFailure> {
        let stopped = matches!(
            machine.phase,
            DurablePhase::Terminal {
                operation: OperationKind::Stop,
                ..
            }
        );
        Ok(ended_and_released(machine) && !(stopped && self.keeps_checkpoints(machine)?))
    }

    /// Whether checkpoints the ended Instance published are still held.
    ///
    /// A launch that failed over the record of an earlier machine left its own in the place of
    /// that one, so it is asked about as well. A destroy records itself only once none is held.
    fn keeps_checkpoints(&mut self, machine: &DurableMachine) -> Result<bool, ManagedFailure> {
        let DurablePhase::Terminal {
            operation, basis, ..
        } = &machine.phase
        else {
            return Ok(false);
        };
        let backend = match basis.as_ref() {
            TerminalBasis::Active { active } => active.backend(),
            TerminalBasis::Launch { intent, .. } => intent.backend,
        };
        if *operation == OperationKind::Destroy || backend != self.backend.kind() {
            return Ok(false);
        }
        self.backend
            .retains_stopped_checkpoint(&machine.instance_id)
            .map_err(|failure| ManagedFailure::Backend(failure.kind()))
    }
}

/// Whether the Instance has ended and the host is owed nothing of its machine.
fn ended_and_released(machine: &DurableMachine) -> bool {
    matches!(machine.phase, DurablePhase::Terminal { .. }) && !owes_release(&machine.phase)
}
