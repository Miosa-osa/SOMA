//! How long a termination waits for the Instance turn.
//!
//! A stop waits for the command its Instance is running, and a command may be allowed a day. A
//! caller that serves many tenants from a bounded pool of engines cannot lend one out for that
//! long, so it bounds the wait once, on the engine, and every termination that engine performs
//! gives up when the turn is still held as the bound ends.

use std::time::{Duration, Instant};

use crate::{Backend, InstanceId, InstanceTurn, OperationId, StateStore, StateStoreFailureKind};

use super::{claim::CLAIM_CHECK, mode::TerminationMode};
use crate::engine::{
    Engine, ManagedFailure, machine_state::DurablePhase, managed_state::store_failure,
};

impl<B, S: StateStore> Engine<B, S> {
    /// Makes every stop, destroy and suspension of this engine give up when another operation
    /// still holds the Instance once it has waited `wait` for it.
    ///
    /// A stop that waits for commands, or a suspension, that gives up fails with the durable
    /// store's `Conflict`, has addressed nothing and may be sent again.
    ///
    /// A destroy, and a stop that ends commands, answers from the record it reads as it gives
    /// up, and fails with that `Conflict` only once it has recorded the end of what it found.
    /// A machine that was active is recorded as being destroyed, or stopped, so no new command
    /// starts on it. A machine a termination of another kind was still ending is recorded the
    /// same way, so that one cannot put it back to active, except that a stop never takes it from a
    /// destroy. A launch still in flight is marked, so it
    /// releases the machine it built instead of publishing it, records its own failure, or puts
    /// back the stopped record it was launched over, and is answered
    /// [`crate::RunFailureKind::LaunchClaimed`]. The same request sent again finishes any of
    /// these. A destroy another destroy is finishing, and a stop another stop or a destroy is
    /// finishing, also answer that `Conflict`, with the record left to that one. So does either over a
    /// suspension whose release is still owed, with the record left as it is.
    ///
    /// Over no record it answers [`crate::ManagedStateError::MachineNotFound`], and over the
    /// record of an Instance that has ended what it answers with the turn, written against the
    /// revision it read. A launch that holds the turn and has not written its record yet is,
    /// for every reader of the store, a launch that began after that answer, and is not ended
    /// by it. Neither is a launch admitted after a termination gave up.
    ///
    /// The bound is only as good as the store's [`StateStore::turn_within`]: a store that keeps
    /// that method's default waits for the turn whatever this says.
    pub const fn bound_termination_wait(&mut self, wait: Duration) {
        self.termination_wait = Some(wait);
    }
}

impl<B: Backend, S: StateStore> Engine<B, S> {
    /// Whether the record says a stop, a destroy or a suspension is ending the Instance and
    /// nobody is: whoever began it holds the Instance turn until it has recorded the end, so an
    /// Instance that is ending while its turn is free was left by a process that died, or by a
    /// termination that gave up waiting.
    ///
    /// A termination that claims writes its record a moment before it asks for the turn, and reads
    /// as interrupted in that moment. This waits for nobody, as far as the store's
    /// [`StateStore::turn_within`] is bounded.
    ///
    /// # Errors
    ///
    /// Returns the durable-store failure if the turn or the record cannot be read.
    pub fn termination_interrupted(
        &mut self,
        instance_id: &InstanceId,
    ) -> Result<bool, ManagedFailure> {
        let turn = self
            .state
            .turn_within(instance_id, Duration::ZERO)
            .map_err(store_failure)?;
        // Read under the turn, so an end recorded since the caller looked is seen.
        Ok(turn.is_some()
            && self.load_machine(instance_id)?.is_some_and(|stored| {
                matches!(stored.machine.phase, DurablePhase::Terminating { .. })
            }))
    }

    /// Takes the turn a termination holds to its end, within the engine's bound if it has one.
    /// `None` says a termination that claims stopped waiting and is answered without the turn.
    ///
    /// A termination that `claims` reads the record before every [`CLAIM_CHECK`] it waits, so a
    /// machine a launch published, or a command that took the turn first, is claimed while this
    /// still waits. The repeated read is only as good as the store's
    /// [`StateStore::turn_within`]: a store that keeps that method's default waits for the turn
    /// once it is asked for. On a store that bounds the wait, one that claims asks for the turn
    /// slice after slice even without a bound, so it holds no place in a queue the store keeps
    /// for callers that wait without one.
    ///
    /// # Errors
    ///
    /// Returns the store's `Conflict` when one that does not claim found the turn still held
    /// as the bound ended, the claim's failure, or the store's own.
    pub(super) fn termination_turn(
        &mut self,
        operation_id: &OperationId,
        instance_id: &InstanceId,
        mode: TerminationMode,
        claims: bool,
    ) -> Result<Option<InstanceTurn>, ManagedFailure> {
        if !claims {
            let gave_up = ManagedFailure::StateStore(StateStoreFailureKind::Conflict);
            return match self.termination_wait {
                None => self.take_turn(instance_id).map(Some),
                Some(wait) => self
                    .state
                    .turn_within(instance_id, wait)
                    .map_err(store_failure)?
                    .map_or(Err(gave_up), |turn| Ok(Some(turn))),
            };
        }
        let started = Instant::now();
        loop {
            self.claim_without_the_turn(operation_id, instance_id, mode, false)?;
            let left = self
                .termination_wait
                .map(|wait| wait.saturating_sub(started.elapsed()));
            let slice = left.map_or(CLAIM_CHECK, |left| left.min(CLAIM_CHECK));
            let turn = self
                .state
                .turn_within(instance_id, slice)
                .map_err(store_failure)?;
            if turn.is_some() || left.is_some_and(|left| left <= CLAIM_CHECK) {
                return Ok(turn);
            }
        }
    }
}
