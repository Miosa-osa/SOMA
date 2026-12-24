use std::time::{Duration, Instant};

use crate::{BackendFailureKind, InstanceId, StateRevision, StateStore, StateStoreFailureKind};

use super::{
    Engine,
    machine_state::{DurableMachine, DurablePhase, VersionedMachine},
    managed::{ManagedFailure, ManagedStateError},
};

/// How long a command, filesystem or terminal call waits for the turn between two reads of the
/// record of the Instance it waits for.
const LAUNCH_CHECK: Duration = Duration::from_millis(100);

/// The pauses between the attempts of [`Engine::persist_machine`], about three seconds in all.
const WRITE_RETRIES: [Duration; 5] = [
    Duration::from_millis(100),
    Duration::from_millis(200),
    Duration::from_millis(400),
    Duration::from_millis(800),
    Duration::from_millis(1600),
];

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
    /// A call whose `caller` goes away while it waits is given up with the failure of a machine
    /// that was busy for the whole wait, because its answer has nobody to go to and a change would
    /// land on what was changed since.
    ///
    /// The repeated read is only as good as the store's [`StateStore::turn_within`]: a store
    /// that keeps that method's default waits for the turn once it is asked for, so there only
    /// a launch whose record was already written when the call arrived is answered at once.
    pub(super) fn operation_turn(
        &mut self,
        instance_id: &InstanceId,
        wait: Option<Duration>,
        caller: Option<&crate::FileCaller>,
    ) -> Result<Option<crate::InstanceTurn>, ManagedFailure> {
        let started = Instant::now();
        // Asked only of a call that had to wait: one that did not is as fresh as its caller.
        let mut waited = false;
        loop {
            if let Some(stored) = self.load_machine(instance_id)?
                && matches!(stored.machine.phase, DurablePhase::Launching { .. })
            {
                return Err(ManagedFailure::State(ManagedStateError::RecoveryRequired));
            }
            let left = wait.map(|wait| wait.saturating_sub(started.elapsed()));
            let slice = left.map_or(LAUNCH_CHECK, |left| left.min(LAUNCH_CHECK));
            let turn = self
                .state
                .turn_within(instance_id, slice)
                .map_err(store_failure)?;
            if (waited || turn.is_none()) && caller.is_some_and(crate::FileCaller::is_gone) {
                return Err(ManagedFailure::Backend(BackendFailureKind::MachineBusy));
            }
            if turn.is_some() {
                return Ok(turn);
            }
            waited = true;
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

    /// Replaces the record like [`Self::replace_machine`], and tries again while the store is
    /// unavailable, which a full or failing disk is.
    ///
    /// This is for the writes around a command, the one that puts a termination back, and the one
    /// that ends a suspension whose machine was read, whose Instance turn the caller holds. A record that wrongly stays executing reads as a command
    /// its process abandoned, and the next call releases the machine for it; one that wrongly
    /// stays terminating refuses every command. So one failed write would cost a sandbox nothing
    /// is wrong with. A store that is still failing after [`WRITE_RETRIES`] is reported as before.
    ///
    /// A failed attempt may have published its record before it failed, and nothing then says that
    /// it is on the disk. So a later attempt reads the record and writes over the one it finds
    /// there of its own: what is reported as written is always a write the store made durable.
    pub(super) fn persist_machine(
        &mut self,
        revision: StateRevision,
        machine: &DurableMachine,
    ) -> Result<StateRevision, ManagedFailure> {
        let unavailable = ManagedFailure::StateStore(StateStoreFailureKind::Unavailable);
        let mut outcome = self.replace_machine(revision, machine);
        for pause in WRITE_RETRIES {
            if outcome.as_ref().err() != Some(&unavailable) {
                break;
            }
            std::thread::sleep(pause);
            outcome = self.load_machine(&machine.instance_id).and_then(|stored| {
                let published = stored.filter(|stored| stored.machine == *machine);
                self.replace_machine(published.map_or(revision, |own| own.revision), machine)
            });
        }
        outcome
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
