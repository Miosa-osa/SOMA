use std::{
    collections::BTreeSet,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use soma::{
    DirectCommand, Engine, ExecuteMachineRequest, ExecutionLimits, InstanceId, InstanceTurn,
    LaunchMachineRequest, MachineShape, MemoryStateStore, OciImage, OperationId, StateRecord,
    StateRevision, StateStore, StateStoreFailure, StateStoreFailureKind, StoredState,
};

use crate::support::{Mode, TestBackend};

#[derive(Clone)]
pub(super) struct FailingCasStore {
    inner: MemoryStateStore,
    failures: Arc<BTreeSet<usize>>,
    calls: Arc<AtomicUsize>,
    /// Whether a failing exchange writes its record before it fails.
    writes: bool,
    /// Whether the process ends at a failing exchange, so that nothing after it happens.
    dies: bool,
}

/// Every attempt a command that follows a launch makes to record its end.
pub(super) const COMMAND_END: [usize; 6] = [3, 4, 5, 6, 7, 8];

impl FailingCasStore {
    pub(super) fn new<const N: usize>(failures: [usize; N]) -> Self {
        Self {
            inner: MemoryStateStore::new(),
            failures: Arc::new(failures.into_iter().collect()),
            calls: Arc::new(AtomicUsize::new(0)),
            writes: false,
            dies: false,
        }
    }

    /// The same, but the process ends at a failing exchange; see [`cut_off`].
    pub(super) fn dying<const N: usize>(failures: [usize; N]) -> Self {
        Self {
            dies: true,
            ..Self::new(failures)
        }
    }

    /// The same, but a failing exchange has published its record when it fails.
    pub(super) fn after_writing<const N: usize>(failures: [usize; N]) -> Self {
        Self {
            writes: true,
            ..Self::new(failures)
        }
    }

    /// How many exchanges were asked for.
    pub(super) fn exchanges(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

/// Runs a call whose process ends at a write of a [`FailingCasStore::dying`].
pub(super) fn cut_off<T>(call: impl FnOnce() -> T) {
    let ended = std::panic::catch_unwind(std::panic::AssertUnwindSafe(call));
    assert!(ended.is_err(), "the call outlived its process");
}

impl StateStore for FailingCasStore {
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
        let call = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        if self.failures.contains(&call) {
            if self.dies {
                std::panic::resume_unwind(Box::new("the process ended"));
            }
            if self.writes {
                self.inner
                    .compare_exchange(instance_id, expected, replacement)?;
            }
            return Err(StateStoreFailure::new(StateStoreFailureKind::Unavailable));
        }
        self.inner
            .compare_exchange(instance_id, expected, replacement)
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

pub(super) struct StaticStore {
    pub(super) record: StateRecord,
}

impl StateStore for StaticStore {
    fn create(
        &mut self,
        _instance_id: &InstanceId,
        _record: StateRecord,
    ) -> Result<StateRevision, StateStoreFailure> {
        Err(StateStoreFailure::new(StateStoreFailureKind::Conflict))
    }

    fn load(
        &mut self,
        _instance_id: &InstanceId,
    ) -> Result<Option<StoredState>, StateStoreFailure> {
        Ok(Some(StoredState::new(
            StateRevision::INITIAL,
            self.record.clone(),
        )))
    }

    fn compare_exchange(
        &mut self,
        _instance_id: &InstanceId,
        _expected: StateRevision,
        _replacement: StateRecord,
    ) -> Result<StateRevision, StateStoreFailure> {
        Err(StateStoreFailure::new(StateStoreFailureKind::Conflict))
    }

    fn release(
        &mut self,
        _instance_id: &InstanceId,
        _expected: StateRevision,
    ) -> Result<(), StateStoreFailure> {
        Err(StateStoreFailure::new(StateStoreFailureKind::Conflict))
    }

    fn list(&mut self) -> Result<Vec<InstanceId>, StateStoreFailure> {
        Ok(Vec::new())
    }

    /// One caller reads this store at a time, so there is no turn to wait for.
    fn turn(&self, _instance_id: &InstanceId) -> Result<InstanceTurn, StateStoreFailure> {
        Ok(InstanceTurn::new(()))
    }
}

/// A store that runs `first_wait` the first time a caller waits for a turn, before it waits.
#[derive(Clone)]
pub(super) struct BeforeFirstWait {
    inner: MemoryStateStore,
    first_wait: Arc<Mutex<Option<Script>>>,
}

type Script = Box<dyn FnOnce() + Send>;

impl BeforeFirstWait {
    pub(super) fn new(inner: MemoryStateStore, first_wait: impl FnOnce() + Send + 'static) -> Self {
        Self {
            inner,
            first_wait: Arc::new(Mutex::new(Some(Box::new(first_wait)))),
        }
    }
}

impl StateStore for BeforeFirstWait {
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
        self.inner
            .compare_exchange(instance_id, expected, replacement)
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

    fn turn_within(
        &self,
        instance_id: &InstanceId,
        wait: Duration,
    ) -> Result<Option<InstanceTurn>, StateStoreFailure> {
        let first_wait = self.first_wait.lock().expect("script poisoned").take();
        if let Some(first_wait) = first_wait {
            first_wait();
        }
        self.inner.turn_within(instance_id, wait)
    }
}

pub(super) fn launch_request(
    operation_id: OperationId,
    instance_id: InstanceId,
) -> LaunchMachineRequest {
    LaunchMachineRequest::new(
        operation_id,
        instance_id,
        OciImage::parse("node:22").expect("image"),
        MachineShape::new(1, 1_024, 8_192).expect("shape"),
    )
}

pub(super) fn execute_request(
    operation_id: OperationId,
    instance_id: InstanceId,
) -> ExecuteMachineRequest {
    ExecuteMachineRequest::new(
        operation_id,
        instance_id,
        DirectCommand::new("/usr/local/bin/node", ["--version"]).expect("command"),
        ExecutionLimits::new(30_000, 1_048_576).expect("limits"),
    )
}

pub(super) fn operation(digit: char) -> OperationId {
    OperationId::new(digit.to_string().repeat(32)).expect("operation")
}

pub(super) fn instance() -> InstanceId {
    InstanceId::new("22222222222222222222222222222222").expect("instance")
}

/// Whether the record no longer says the Instance is running a command.
///
/// A fake host that lets its command return as soon as a cleanup was asked for races the write
/// that records the release, and the command then wins and reads as having succeeded. On a real
/// host the command fails with its machine, so the fake one waits for the record.
pub(super) fn command_ended(store: &MemoryStateStore) -> bool {
    let stored = store.clone().load(&instance()).expect("load");
    stored.is_none_or(|stored| {
        !String::from_utf8_lossy(stored.record().as_bytes()).contains(r#""state":"executing""#)
    })
}

pub(super) fn valid_active_record() -> StateRecord {
    let (backend, _) = TestBackend::new(Mode::Happy);
    let mut store = MemoryStateStore::new();
    let mut engine = Engine::with_state_store(backend, store.clone());
    engine
        .launch_machine(launch_request(operation('1'), instance()))
        .expect("launch fixture");
    store
        .load(&instance())
        .expect("load fixture")
        .expect("fixture record")
        .record()
        .clone()
}
