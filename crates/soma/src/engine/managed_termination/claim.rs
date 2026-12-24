//! How a destroy ends an Instance without waiting for the command it is running.
//!
//! A command holds the Instance turn for as long as it runs, and [`crate::ExecutionLimits`] lets
//! that be a day. A stop is a request to end the machine once its work is done, so it waits. A
//! destroy is not: a sandbox past its lifetime, or one with a hung command, has to end. So a
//! destroy first moves the record, without the turn, to a phase no command can start from, and
//! only then takes the turn. A stop that asked to end commands does the same and is recorded as
//! a stop.
//!
//! What ends a command that is running is the backend's cleanup, asked for here without the
//! turn. A backend whose machine answers one caller at a time cannot serve that cleanup while
//! the command runs: the hosted KVM machine host is one, and there the cleanup waits behind the
//! command for as long as the backend waits for a release, then fails with the record left as
//! the command wrote it. Such a destroy is answered as a failure and is sent again; it does not
//! end the command.
//!
//! A launch holds the turn too, and its record names no machine a destroy could release yet. A
//! destroy waits for it, reading the record again every [`CLAIM_CHECK`], so the machine the
//! launch publishes is claimed before a command can take it.
//!
//! One that stops waiting answers from the record it then reads, and never as having given up
//! over a record that needs no turn. A record left launching is marked: the launch cannot
//! publish over the mark, releases what it built and records its own end, and no launch is
//! admitted over a marked record. A machine another stop or suspension is ending is claimed
//! from it, so that one's failure cannot put the machine back. No record is no Instance, and
//! the record of an Instance that has ended is decided as it would be under the turn, against
//! its revision, except that a suspension whose release is still owed is left as it is: asking
//! for that release needs the turn. Only that record, one that was claimed or marked, or one that
//! an operation this one may not finish is ending, is answered as still held.

use std::time::Duration;

use crate::{Backend, ExecutionReceipt, StateStore, StateStoreFailureKind};

use super::{admission::TerminationAdmission, mode::TerminationMode};
use crate::engine::{
    Engine, ManagedFailure, ManagedStateError, RunFailureKind, machine_state::DurablePhase,
};

const HELD: ManagedFailure = ManagedFailure::StateStore(StateStoreFailureKind::Conflict);

/// How long a termination that claims waits for the turn between two reads of the record.
pub(super) const CLAIM_CHECK: Duration = Duration::from_millis(50);

impl<B: Backend, S: StateStore> Engine<B, S> {
    /// Leaves the record in a phase no command can start from, asking the backend to release the
    /// machine under a command that is running.
    ///
    /// The record's revision decides every race with a command, a launch, a stop or another
    /// destroy: the loser reads the record again. `giving_up` says the caller is about to stop
    /// waiting for the turn; only then is a record left launching marked, or a machine another
    /// termination is ending claimed from it. Any other record is left as it is.
    ///
    /// # Errors
    ///
    /// Returns the forced cleanup's failure when a command still runs after it, with the record
    /// left as the command wrote it, so a later request tries again.
    pub(super) fn claim_without_the_turn(
        &mut self,
        operation_id: &crate::OperationId,
        instance_id: &crate::InstanceId,
        mode: TerminationMode,
        giving_up: bool,
    ) -> Result<(), ManagedFailure> {
        let mut interrupted = None;
        loop {
            let Some(mut stored) = self.load_machine(instance_id)? else {
                return Ok(());
            };
            let claimed = match stored.machine.phase {
                DurablePhase::Active { active } => self
                    .begin_termination(stored.revision, operation_id, instance_id, mode, active)
                    .map(|_| ()),
                // Asked once. The backend bounds the cleanup; asking again for every command that
                // follows a failed one would not be bounded.
                DurablePhase::Executing {
                    active,
                    operation_id,
                    request_fingerprint,
                } => {
                    if let Some(failure) = interrupted {
                        return Err(failure);
                    }
                    interrupted = Some(self.recover_interrupted_execution(
                        stored.revision,
                        instance_id,
                        *active,
                        operation_id,
                        request_fingerprint,
                    ));
                    continue;
                }
                DurablePhase::Launching {
                    ending: ref mut ending @ false,
                    ..
                } if giving_up => {
                    *ending = true;
                    self.replace_machine(stored.revision, &stored.machine)
                        .map(|_| ())
                }
                // Whoever is ending it holds the turn and may yet fail and put the machine back
                // to active. Its writes are against the revision this one replaces. One of the
                // same kind is left to finish: taking its record would only fail both callers. A
                // destroy that keeps published checkpoints is recorded as a stop, so that holds
                // for two of those as well.
                DurablePhase::Terminating {
                    active,
                    operation,
                    operation_id: existing,
                    ..
                } if giving_up
                    && operation != mode.operation()
                    && existing != *operation_id
                    && mode.may_finish(operation, false) =>
                {
                    self.begin_termination(stored.revision, operation_id, instance_id, mode, active)
                        .map(|_| ())
                }
                _ => return Ok(()),
            };
            match claimed {
                Ok(()) => return Ok(()),
                Err(ManagedFailure::StateStore(StateStoreFailureKind::Conflict)) => {}
                Err(failure) => return Err(failure),
            }
        }
    }

    /// Answers a termination that stopped waiting for the turn, from the record alone.
    ///
    /// # Errors
    ///
    /// Returns the store's `Conflict` when the record was claimed or marked here or is still
    /// being ended by another operation, or is a suspension that owes its release, [`ManagedStateError::MachineNotFound`] when there is
    /// no record, and otherwise what the same termination answers an ended Instance under the
    /// turn.
    pub(super) fn end_without_the_turn(
        &mut self,
        operation_id: &crate::OperationId,
        instance_id: &crate::InstanceId,
        mode: TerminationMode,
    ) -> Result<ExecutionReceipt, ManagedFailure> {
        loop {
            self.claim_without_the_turn(operation_id, instance_id, mode, true)?;
            let Some(stored) = self.load_machine(instance_id)? else {
                return Err(ManagedFailure::State(ManagedStateError::MachineNotFound));
            };
            match stored.machine.phase {
                DurablePhase::Terminal { .. } | DurablePhase::Recovery { .. } => {}
                // It moved since the claim read it: a launch wrote its record, or published.
                DurablePhase::Launching { ending: false, .. }
                | DurablePhase::Active { .. }
                | DurablePhase::Executing { .. } => continue,
                DurablePhase::Launching { .. } | DurablePhase::Terminating { .. } => {
                    return Err(HELD);
                }
            }
            let ended = match self.admit_termination(operation_id, instance_id, mode, stored)? {
                TerminationAdmission::Replay(receipt) => return Ok(receipt),
                TerminationAdmission::AlreadyEnded(context) => {
                    self.record_ended_destroy(operation_id.clone(), instance_id, mode, context)
                }
                TerminationAdmission::NeverLaunched {
                    revision,
                    intent,
                    cleaned: true,
                } => {
                    let operation_id = operation_id.clone();
                    self.destroy_never_launched(operation_id, instance_id, revision, *intent, true)
                }
                // Only a suspension that owes the host its release gets here, and asking for that
                // needs the turn. Its record stays, and no command can start over it.
                _ => return Err(HELD),
            };
            // Whoever holds the turn replaced the record first: it is read again.
            let lost = RunFailureKind::StateStore {
                kind: StateStoreFailureKind::Conflict,
            };
            match ended {
                Err(ManagedFailure::Operation(failure)) if failure.kind() == lost => {}
                ended => return ended,
            }
        }
    }
}
