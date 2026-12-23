//! How a destroy ends an Instance without waiting for the command it is running.
//!
//! A command holds the Instance turn for as long as it runs, and [`crate::ExecutionLimits`] lets
//! that be a day. A stop is a request to end the machine once its work is done, so it waits. A
//! destroy is not: a sandbox past its lifetime, or one with a hung command, has to end. So a
//! destroy first moves the record, without the turn, to a phase no command can start from, and
//! only then takes the turn. What can hold the turn by then is one filesystem or terminal
//! operation, or one termination, and the backend bounds each of those.

use crate::{Backend, StateStore, StateStoreFailureKind};

use super::mode::TerminationMode;
use crate::engine::{Engine, ManagedFailure, machine_state::DurablePhase};

impl<B: Backend, S: StateStore> Engine<B, S> {
    /// Leaves the record in a phase no command can start from, ending a running command.
    ///
    /// The record's revision decides every race with a command, a stop or another destroy: the
    /// loser reads the record again. An Instance that is neither active nor executing is left to
    /// the admission that follows under the turn.
    ///
    /// # Errors
    ///
    /// Returns the forced cleanup's failure when a command still runs after it, with the record
    /// left as the command wrote it, so a later destroy tries again.
    pub(super) fn claim_for_destroy(
        &mut self,
        operation_id: &crate::OperationId,
        instance_id: &crate::InstanceId,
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
                        TerminationMode::Forced,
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
