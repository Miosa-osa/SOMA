//! What becomes of a machine whose command lost the process that sent it (ADR 0117).
//!
//! The record still says a command runs, and the caller that reads it holds the Instance turn, so
//! nobody is left to record how it ended. The command itself may have finished: a machine that is
//! held by a process of its own does not notice that its caller died.

use crate::{
    Backend, BackendFailureKind, CleanupEvidence, CommandEnd, FileCaller, Milestone, MilestoneKind,
    Observation, ObservationUnavailable, StateStore, TerminalStatus,
};

use super::{durable_with_phase, receipt::execution_receipt};
use crate::engine::{
    Engine, ManagedFailure,
    machine_state::{DurablePhase, ExecutionTombstone, VersionedMachine},
    managed_state::store_failure,
};

impl<B: Backend, S: StateStore> Engine<B, S> {
    /// Puts a machine back to active when its backend proves that the interrupted command ended.
    ///
    /// The operation is remembered, so sending it again never runs the command twice. A record of
    /// any other phase, and one the backend has no proof for, is returned as it was. The caller
    /// holds the Instance turn.
    ///
    /// # Errors
    ///
    /// [`BackendFailureKind::MachineBusy`] while the command may still run, or when `caller` went
    /// away while the backend was asked, with nothing changed,
    /// and the store's failure when the record could not be written.
    pub(in crate::engine) fn settle_interrupted(
        &mut self,
        stored: VersionedMachine,
        caller: Option<&FileCaller>,
    ) -> Result<VersionedMachine, ManagedFailure> {
        let DurablePhase::Executing {
            active,
            operation_id,
            request_fingerprint,
        } = &stored.machine.phase
        else {
            return Ok(stored);
        };
        let instance_id = &stored.machine.instance_id;
        if active.backend() != self.backend.kind() {
            return Ok(stored);
        }
        match self.backend.command_end(instance_id) {
            CommandEnd::Ended if !caller.is_some_and(FileCaller::is_gone) => {}
            CommandEnd::Ended | CommandEnd::StillRunning => {
                return Err(ManagedFailure::Backend(BackendFailureKind::MachineBusy));
            }
            CommandEnd::Unknown => return Ok(stored),
        }
        let receipt = execution_receipt(
            operation_id,
            instance_id,
            active,
            request_fingerprint.clone(),
            vec![Milestone::new(MilestoneKind::Accepted, 0)],
            TerminalStatus::Failed,
            Observation::Unavailable(ObservationUnavailable::NotReached),
            CleanupEvidence::not_owned(),
        );
        let mut active = active.clone();
        active.record_completed(
            ExecutionTombstone::without_a_result(&receipt).map_err(store_failure)?,
        );
        let machine = durable_with_phase(instance_id, DurablePhase::Active { active });
        let revision = self.persist_machine(stored.revision, &machine)?;
        Ok(VersionedMachine { revision, machine })
    }
}
