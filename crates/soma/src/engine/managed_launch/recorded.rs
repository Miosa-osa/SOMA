//! What a durable record says its machine was launched as, for a caller that restores or forks it.

use crate::{Backend, InstanceId, MachineShape, StateStore};

use super::{Engine, ManagedFailure};
use crate::engine::machine_state::{ActiveMachine, DurablePhase};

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
        let shape = match &stored.machine.phase {
            DurablePhase::Launching {
                intent,
                prior_stop: Some(_),
                ..
            } => Some(&intent.requested_shape),
            _ => stored.machine.checkpoint_source().map(ActiveMachine::shape),
        };
        Ok(shape.cloned())
    }
}
