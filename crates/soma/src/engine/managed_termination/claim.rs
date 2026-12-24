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

use crate::{Backend, StateStore, StateStoreFailureKind};

use super::mode::TerminationMode;
use crate::engine::{Engine, ManagedFailure, machine_state::DurablePhase};

impl<B: Backend, S: StateStore> Engine<B, S> {
    /// Leaves the record in a phase no command can start from, asking the backend to release the
    /// machine under a command that is running.
    ///
    /// The record's revision decides every race with a command, a stop or another destroy: the
    /// loser reads the record again. An Instance that is neither active nor executing is left to
    /// the admission that follows under the turn.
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
    ) -> Result<(), ManagedFailure> {
        let mut interrupted = None;
        loop {
            let Some(stored) = self.load_machine(instance_id)? else {
                return Ok(());
            };
            match stored.machine.phase {
                DurablePhase::Active { active } => {
                    match self.begin_termination(
                        stored.revision,
                        operation_id,
                        instance_id,
                        mode,
                        active,
                    ) {
                        Ok(_) => return Ok(()),
                        Err(ManagedFailure::StateStore(StateStoreFailureKind::Conflict)) => {}
                        Err(failure) => return Err(failure),
                    }
                }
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
                }
                _ => return Ok(()),
            }
        }
    }
}
