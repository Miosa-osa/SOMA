//! What a durable record says became of its Instance's launch, for a caller that started one
//! and did not live to read its answer.

use crate::{Backend, InstanceId, OperationId, SandboxLiveness, StateStore};

use super::{Engine, ManagedFailure};
use crate::engine::machine_state::{ActiveMachine, DurablePhase, TerminalBasis};

/// What became of one launch of an Instance, as the Instance's durable record tells it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LaunchSettlement {
    /// The store holds no record of the Instance: no launch of it was admitted, or its record has
    /// since been released.
    NoRecord,
    /// The launch produced a machine that ran, whether or not it still does.
    Ran,
    /// The launch ended without a machine that ran, and holds nothing on the host.
    NeverRan,
    /// The record cannot say yet. The launch is in flight, or was left unfinished with something
    /// that may still serve it, or failed and has not released what it took, or the record is of
    /// another launch of the same Instance and keeps nothing of this one.
    Unsettled,
}

impl<B: Backend, S: StateStore> Engine<B, S> {
    /// Reads what became of the launch `launch` of `instance` from the Instance's durable record.
    ///
    /// A record says a machine ran only of the launch that its machine's launch receipt names,
    /// and says a launch never ran only of the launch whose intent it holds. A record of any
    /// other launch of the same Instance answers [`LaunchSettlement::Unsettled`]: a launch over a
    /// stopped record that failed puts the stopped record back, and that record tells of the
    /// machine stopped before it, not of the launch that failed.
    ///
    /// The record keeps one launch. Once another launch of the Instance replaced it, or it was
    /// released, nothing here tells what the earlier launch did.
    ///
    /// # Errors
    ///
    /// Returns the durable-store failure if the record cannot be read.
    pub fn launch_settlement(
        &mut self,
        instance: &InstanceId,
        launch: &OperationId,
    ) -> Result<LaunchSettlement, ManagedFailure> {
        let Some(stored) = self.load_machine(instance)? else {
            return Ok(LaunchSettlement::NoRecord);
        };
        let ran = |active: &ActiveMachine| {
            if active.launch_receipt.operation_id() == launch {
                LaunchSettlement::Ran
            } else {
                LaunchSettlement::Unsettled
            }
        };
        Ok(match &stored.machine.phase {
            DurablePhase::Active { active }
            | DurablePhase::Executing { active, .. }
            | DurablePhase::Terminating { active, .. } => ran(active),
            // Left launching by a process that is gone. Its machine went with its host, and only
            // this engine's own backend can say that the host is gone. A stopped record under
            // the launch is of an earlier machine and says nothing of this launch.
            DurablePhase::Launching { intent, .. } if &intent.operation_id == launch => {
                if intent.backend == self.backend.kind()
                    && self.backend.liveness(instance) == SandboxLiveness::Absent
                {
                    LaunchSettlement::NeverRan
                } else {
                    LaunchSettlement::Unsettled
                }
            }
            // Another launch over the record this one's machine was stopped into.
            DurablePhase::Launching {
                prior_stop: Some(stopped),
                ..
            } => match &stopped.phase {
                DurablePhase::Terminal { basis, .. } => match basis.as_ref() {
                    TerminalBasis::Active { active } => ran(active),
                    TerminalBasis::Launch { .. } => LaunchSettlement::Unsettled,
                },
                _ => LaunchSettlement::Unsettled,
            },
            DurablePhase::Launching { .. } | DurablePhase::Recovery { .. } => {
                LaunchSettlement::Unsettled
            }
            DurablePhase::Terminal { basis, receipt, .. } => match basis.as_ref() {
                TerminalBasis::Active { active } => ran(active),
                TerminalBasis::Launch { intent }
                    if &intent.operation_id == launch && receipt.cleanup().is_complete() =>
                {
                    LaunchSettlement::NeverRan
                }
                TerminalBasis::Launch { .. } => LaunchSettlement::Unsettled,
            },
        })
    }
}
