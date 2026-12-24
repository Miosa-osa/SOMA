//! What a durable record says its machine was launched as, for a caller that restores or forks it.

use crate::{Backend, InstanceId, MachineShape, StateStore};

use super::{Engine, ManagedFailure};
use crate::engine::{
    machine_state::{ActiveMachine, DurablePhase},
    managed_state::store_failure,
};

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
    /// Returns the name the record of an Instance holds, in whatever phase it is.
    ///
    /// It says who may discard the Instance's checkpoints. They outlive a suspension and a launch
    /// that failed over one, which [`Self::restore_owner`] does not answer for, because nothing
    /// can be restored or forked over such a record.
    ///
    /// # Errors
    /// Returns the durable-store failure if the record cannot be read.
    pub fn checkpoint_owner(
        &mut self,
        instance: &InstanceId,
    ) -> Result<Option<crate::MachineName>, ManagedFailure> {
        let stored = self.load_machine(instance)?;
        Ok(stored.and_then(|stored| stored.machine.machine_name().cloned()))
    }

    /// Whether the record of `instance` holds an unfinished restore of a checkpoint that may have
    /// replaced the disk of `volume`.
    ///
    /// Only that restore sent again, or a destroy, puts the replaced disk back, and only while
    /// nothing else was handed the volume, so a caller asks before it opens or moves one. A start
    /// on the volume's present disk replaces nothing and is not one. Whatever over a stopped
    /// record cannot be told from a restore is answered as one.
    ///
    /// # Errors
    /// Returns the durable-store failure if the record cannot be read.
    pub fn unfinished_restore(
        &mut self,
        instance: &InstanceId,
        volume: &[u8; 16],
    ) -> Result<bool, ManagedFailure> {
        let Some(stored) = self.load_machine(instance)? else {
            return Ok(false);
        };
        let DurablePhase::Launching {
            intent,
            prior_stop: Some(_),
            ..
        } = &stored.machine.phase
        else {
            return Ok(false);
        };
        let machine = (
            &intent.workload,
            instance,
            intent.machine_name.as_ref(),
            &intent.requested_shape,
        );
        Ok(!crate::fingerprint::names_workspace(
            &intent.request_fingerprint,
            machine,
            volume,
        ))
    }

    /// Every Instance [`Self::unfinished_restore`] answers yes for, and every one whose record
    /// cannot be read, which may be one too.
    ///
    /// # Errors
    /// Returns the durable-store failure if the store cannot be enumerated.
    pub fn unfinished_restores(
        &mut self,
        volume: &[u8; 16],
    ) -> Result<Vec<InstanceId>, ManagedFailure> {
        let mut instances = self.state.list().map_err(store_failure)?;
        instances.retain(|instance| self.unfinished_restore(instance, volume).unwrap_or(true));
        Ok(instances)
    }
}
