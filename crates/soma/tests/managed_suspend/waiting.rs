//! A suspension that ends before its machine was asked for anything.

use std::{
    collections::VecDeque,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::Arc,
};

use soma::{
    BackendFailureKind, DirectCommand, Engine, ExecuteMachineRequest, ExecutionLimits, InstanceId,
    InstanceTurn, ManagedFailure, MemoryStateStore, StateRecord, StateRevision, StateStore,
    StateStoreFailure, StateStoreFailureKind, StoredState,
};

use super::{
    Capturing, launch, operation,
    support::{Mode, TestBackend},
    suspend,
};

/// The record said that the Instance was being suspended while the suspension only waited, so the
/// next process ended a machine that had been asked for nothing.
#[test]
fn a_suspension_whose_process_died_waiting_for_the_machine_leaves_it_running() {
    let (backend, calls) = TestBackend::new(Mode::Happy);
    let mut engine = Engine::new(Capturing {
        inner: backend,
        fails: None,
        dies_waiting: true,
        checkpoints: Arc::default(),
        releases: VecDeque::new(),
    });
    let instance = launch(&mut engine);
    let request = suspend(&instance, '5');
    catch_unwind(AssertUnwindSafe(|| engine.suspend_machine(&request))).expect_err("died");

    assert_eq!(engine.termination_interrupted(&instance), Ok(false));
    engine
        .execute_machine(ExecuteMachineRequest::new(
            operation('6'),
            instance,
            DirectCommand::new("/usr/local/bin/node", ["--version"]).expect("command"),
            ExecutionLimits::new(30_000, 16 * 1024 * 1024).expect("limits"),
        ))
        .expect("still runs");
    assert_eq!(
        *calls.lock().expect("call log poisoned"),
        ["resolve", "launch", "execute"]
    );
}

/// Publishes the record that says the Instance is being suspended, and answers that it could not
/// be written, as a store does whose sync fails after the record has its name.
struct PublishesAndFails {
    inner: MemoryStateStore,
    exchanges: usize,
}

impl StateStore for PublishesAndFails {
    fn create(
        &mut self,
        instance_id: &InstanceId,
        record: StateRecord,
    ) -> Result<StateRevision, StateStoreFailure> {
        self.inner.create(instance_id, record)
    }
    fn load(&mut self, instance_id: &InstanceId) -> Result<Option<StoredState>, StateStoreFailure> {
        self.inner.load(instance_id)
    }
    fn compare_exchange(
        &mut self,
        instance_id: &InstanceId,
        expected: StateRevision,
        replacement: StateRecord,
    ) -> Result<StateRevision, StateStoreFailure> {
        let written = self
            .inner
            .compare_exchange(instance_id, expected, replacement)?;
        self.exchanges += 1;
        // The first ends the launch.
        if self.exchanges == 2 {
            return Err(StateStoreFailure::new(StateStoreFailureKind::Unavailable));
        }
        Ok(written)
    }
    fn release(
        &mut self,
        instance_id: &InstanceId,
        expected: StateRevision,
    ) -> Result<(), StateStoreFailure> {
        self.inner.release(instance_id, expected)
    }
    fn list(&mut self) -> Result<Vec<InstanceId>, StateStoreFailure> {
        self.inner.list()
    }
    fn turn(&self, instance_id: &InstanceId) -> Result<InstanceTurn, StateStoreFailure> {
        self.inner.turn(instance_id)
    }
}

/// The suspension was answered with the conflict that says another termination has taken the
/// record, and the record it had published itself refused every command.
#[test]
fn a_suspension_whose_record_was_published_by_a_failed_write_leaves_the_instance_running() {
    let (inner, _) = TestBackend::new(Mode::Happy);
    let backend = Capturing {
        inner,
        fails: None,
        dies_waiting: false,
        checkpoints: Arc::default(),
        releases: VecDeque::new(),
    };
    let store = PublishesAndFails {
        inner: MemoryStateStore::new(),
        exchanges: 0,
    };
    let mut engine = Engine::with_state_store(backend, store);
    let instance = launch(&mut engine);
    assert_eq!(
        engine.suspend_machine(&suspend(&instance, '5')),
        Err(ManagedFailure::Backend(BackendFailureKind::MachineBusy))
    );
    engine
        .execute_machine(ExecuteMachineRequest::new(
            operation('6'),
            instance,
            DirectCommand::new("/usr/local/bin/node", ["--version"]).expect("command"),
            ExecutionLimits::new(30_000, 16 * 1024 * 1024).expect("limits"),
        ))
        .expect("still runs");
}
