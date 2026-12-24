//! How long a termination waits for the Instance turn.
//!
//! A stop waits for the command its Instance is running, and a command may be allowed a day. A
//! caller that serves many tenants from a bounded pool of engines cannot lend one out for that
//! long, so it bounds the wait once, on the engine, and every termination that engine performs
//! gives up when the turn is still held as the bound ends.

use std::time::Duration;

use crate::{InstanceId, InstanceTurn, StateStore, StateStoreFailureKind};

use crate::engine::{Engine, ManagedFailure, managed_state::store_failure};

impl<B, S: StateStore> Engine<B, S> {
    /// Makes every stop, destroy and suspension of this engine give up when another operation
    /// still holds the Instance once it has waited `wait` for it.
    ///
    /// One that gives up fails with the durable store's `Conflict` and may be sent again. A stop
    /// or a suspension that gave up addressed nothing. A destroy, or a stop that ends commands,
    /// has by then recorded that the Instance is being ended, so no new command starts, and the
    /// same or a later request finishes it.
    ///
    /// The bound is only as good as the store's [`StateStore::turn_within`]: a store that keeps
    /// that method's default waits for the turn whatever this says.
    pub const fn bound_termination_wait(&mut self, wait: Duration) {
        self.termination_wait = Some(wait);
    }

    /// Takes the turn a termination holds to its end, within the engine's bound if it has one.
    pub(super) fn termination_turn(
        &self,
        instance_id: &InstanceId,
    ) -> Result<InstanceTurn, ManagedFailure> {
        match self.termination_wait {
            None => self.take_turn(instance_id),
            Some(wait) => self
                .state
                .turn_within(instance_id, wait)
                .map_err(store_failure)?
                .ok_or(ManagedFailure::StateStore(StateStoreFailureKind::Conflict)),
        }
    }
}
