use std::time::{Duration, Instant};

use crate::{InstanceId, StateRevision, StateStore, StateStoreFailureKind};

use super::{
    Engine,
    machine_state::{DurableMachine, DurablePhase, VersionedMachine},
    managed::{ManagedFailure, ManagedStateError},
};

/// How long a command, filesystem or terminal call waits for the turn between two reads of the
/// record of the Instance it waits for.
const LAUNCH_CHECK: Duration = Duration::from_millis(100);

impl<B, S: StateStore> Engine<B, S> {
    /// Waits for the one turn at `instance_id`'s machine; see [`StateStore::turn`].
    pub(super) fn take_turn(
        &self,
        instance_id: &InstanceId,
    ) -> Result<crate::InstanceTurn, ManagedFailure> {
        self.state.turn(instance_id).map_err(store_failure)
    }

    /// Takes the turn for a command, a filesystem call or a terminal call, waiting for it for as
    /// long as `wait` says or without a bound, but never behind a launch.
    ///
    /// Such a call waits for the command its Instance is running. It does not wait for a launch:
    /// an Instance that is launching answers [`ManagedStateError::RecoveryRequired`] at once, as
    /// it did before a launch held the turn, and a caller asks again. So the record is read
    /// before the turn is asked for and again every [`LAUNCH_CHECK`] the turn stays held, and a
    /// record that says launching ends the wait. `None` says the turn was still held as `wait`
    /// ended.
    ///
    /// The repeated read is only as good as the store's [`StateStore::turn_within`]: a store
    /// that keeps that method's default waits for the turn once it is asked for, so there only
    /// a launch whose record was already written when the call arrived is answered at once.
    pub(super) fn operation_turn(
        &mut self,
        instance_id: &InstanceId,
        wait: Option<Duration>,
    ) -> Result<Option<crate::InstanceTurn>, ManagedFailure> {
        let started = Instant::now();
        loop {
            if let Some(stored) = self.load_machine(instance_id)?
                && matches!(stored.machine.phase, DurablePhase::Launching { .. })
            {
                return Err(ManagedFailure::State(ManagedStateError::RecoveryRequired));
            }
            let left = wait.map(|wait| wait.saturating_sub(started.elapsed()));
            let slice = left.map_or(LAUNCH_CHECK, |left| left.min(LAUNCH_CHECK));
            if let Some(turn) = self
                .state
                .turn_within(instance_id, slice)
                .map_err(store_failure)?
            {
                return Ok(Some(turn));
            }
            if left.is_some_and(|left| left <= LAUNCH_CHECK) {
                return Ok(None);
            }
        }
    }

    pub(super) fn load_machine(
        &mut self,
        instance_id: &InstanceId,
    ) -> Result<Option<VersionedMachine>, ManagedFailure> {
        self.state
            .load(instance_id)
            .map_err(store_failure)?
            .map(|stored| DurableMachine::decode(&stored, instance_id).map_err(store_failure))
            .transpose()
    }

    pub(super) fn create_machine(
        &mut self,
        machine: &DurableMachine,
    ) -> Result<StateRevision, ManagedFailure> {
        let record = machine.encode().map_err(store_failure)?;
        self.state
            .create(&machine.instance_id, record)
            .map_err(store_failure)
    }

    pub(super) fn replace_machine(
        &mut self,
        revision: StateRevision,
        machine: &DurableMachine,
    ) -> Result<StateRevision, ManagedFailure> {
        let record = machine.encode().map_err(store_failure)?;
        self.state
            .compare_exchange(&machine.instance_id, revision, record)
            .map_err(store_failure)
    }
}

pub(super) fn store_failure(failure: crate::StateStoreFailure) -> ManagedFailure {
    ManagedFailure::StateStore(failure.kind())
}

pub(super) fn is_store_conflict(failure: &ManagedFailure) -> bool {
    matches!(
        failure,
        ManagedFailure::StateStore(StateStoreFailureKind::Conflict)
    )
}
