//! What a durable record says its machine was launched as, for a caller that restores or forks it.

use crate::{Backend, InstanceId, MachineShape, OperationKind, StateStore};

use super::{Engine, ManagedFailure};
use crate::engine::machine_state::{DurablePhase, TerminalBasis};

impl<B: Backend, S: StateStore> Engine<B, S> {
    /// Returns the shape an Instance was launched with, as its durable record holds it.
    ///
    /// A restore and a fork are admitted only for the exact recorded shape, so a caller that did
    /// not keep the shape it launched with reads it here instead of computing one that may have
    /// drifted. It answers for the same records [`Self::restore_owner`] answers for, apart from
    /// an imported recovery, whose record holds no shape.
    ///
    /// # Errors
    /// Returns the durable-store failure if the record cannot be read.
    pub fn recorded_shape(
        &mut self,
        instance: &InstanceId,
    ) -> Result<Option<MachineShape>, ManagedFailure> {
        let Some(stored) = self.load_machine(instance)? else {
            return Ok(None);
        };
        let shape = match stored.machine.phase {
            DurablePhase::Terminal {
                operation: OperationKind::Stop,
                basis,
                ..
            } => match *basis {
                TerminalBasis::Active { active } => Some(active.shape().clone()),
                TerminalBasis::Launch { .. } => None,
            },
            DurablePhase::Launching {
                intent,
                prior_stop: Some(_),
                ..
            } => Some(intent.requested_shape.clone()),
            DurablePhase::Active { active }
            | DurablePhase::Executing { active, .. }
            | DurablePhase::Terminating {
                active,
                operation: OperationKind::Stop,
                ..
            } => Some(active.shape().clone()),
            _ => None,
        };
        Ok(shape)
    }
}
