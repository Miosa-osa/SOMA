//! What a command, a filesystem call, a terminal call and a repeated create are answered while a
//! launch holds the Instance turn.
//!
//! A launch holds the turn from its admission to its answer. Calls that wait for the turn behind
//! a command must not wait behind a launch as well: they answer that the Instance is launching,
//! as they did before a launch took the turn, and the caller asks again.

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};

use soma::{
    Engine, FileMachineRequest, FileOperation, InstanceId, InstanceTurn, ManagedFailure,
    ManagedStateError, MemoryStateStore, PtyMachineRequest, PtyOperation, StateRecord,
    StateRevision, StateStore, StateStoreFailure, StoredState,
};

use crate::{
    fixtures::{execute_request, instance, launch_request, operation},
    support::{Mode, TestBackend},
};

const LAUNCHING: ManagedFailure = ManagedFailure::State(ManagedStateError::RecoveryRequired);

/// Runs `call` on its own thread and answers what it failed with, or panics when it is still
/// waiting long after a call that does not wait for a launch has answered.
fn refusal<T: Send + 'static>(
    call: impl FnOnce() -> Result<T, ManagedFailure> + Send + 'static,
) -> ManagedFailure {
    let (answered, answer) = mpsc::channel();
    thread::spawn(move || answered.send(call().err()));
    answer
        .recv_timeout(Duration::from_secs(10))
        .expect("the call waited behind the launch")
        .expect("an Instance that is launching serves nothing")
}

/// Every operation one sandbox call may send, against `store`.
fn calls<S: StateStore + Clone + Send + 'static>(
    backend: &TestBackend,
    store: &S,
) -> [ManagedFailure; 3] {
    let engine = || Engine::with_state_store(backend.clone(), store.clone());
    let (mut command, mut file, mut terminal) = (engine(), engine(), engine());
    [
        refusal(move || command.execute_machine(execute_request(operation('4'), instance()))),
        refusal(move || {
            file.file_machine(FileMachineRequest::new(
                operation('5'),
                instance(),
                FileOperation::Read {
                    path: b"/etc/hostname".to_vec(),
                },
            ))
        }),
        refusal(move || {
            terminal.pty_machine(PtyMachineRequest::new(
                operation('6'),
                instance(),
                PtyOperation::Open {
                    columns: 80,
                    rows: 24,
                },
            ))
        }),
    ]
}

/// A store whose first read finds no record, as a call does that arrives after a launch took the
/// turn and before it wrote its record.
#[derive(Clone)]
struct LateRecord {
    inner: MemoryStateStore,
    hidden: Arc<AtomicBool>,
}

impl StateStore for LateRecord {
    fn create(
        &mut self,
        instance_id: &InstanceId,
        record: StateRecord,
    ) -> Result<StateRevision, StateStoreFailure> {
        self.inner.create(instance_id, record)
    }

    fn load(&mut self, instance_id: &InstanceId) -> Result<Option<StoredState>, StateStoreFailure> {
        if self.hidden.swap(false, Ordering::SeqCst) {
            return Ok(None);
        }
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
        self.inner.turn_within(instance_id, wait)
    }
}

#[test]
fn a_command_a_file_call_and_a_terminal_call_do_not_wait_behind_a_launch() {
    let (backend, log) = TestBackend::new(Mode::Happy);
    let (launching, gate) = backend.clone().with_launch_gate();
    let store = MemoryStateStore::new();
    let launcher = {
        let store = store.clone();
        thread::spawn(move || {
            Engine::with_state_store(launching, store)
                .launch_machine(launch_request(operation('1'), instance()))
        })
    };
    gate.wait_until_started();

    assert_eq!(calls(&backend, &store), [LAUNCHING, LAUNCHING, LAUNCHING]);

    // A call that read no record yet is already waiting for the turn when the launch writes
    // one. It reads the record again while it waits rather than sitting out the launch.
    for _ in 0..3 {
        let late = LateRecord {
            inner: store.clone(),
            hidden: Arc::new(AtomicBool::new(true)),
        };
        let mut engine = Engine::with_state_store(backend.clone(), late);
        let waited =
            refusal(move || engine.execute_machine(execute_request(operation('7'), instance())));
        assert_eq!(waited, LAUNCHING);
    }

    gate.release();
    launcher
        .join()
        .expect("launcher joins")
        .expect("the launch publishes its machine");
    let log = log.lock().expect("call log poisoned");
    assert!(
        !log.iter()
            .any(|call| matches!(*call, "execute" | "file" | "pty")),
        "a call reached a machine that was still launching: {log:?}"
    );
}

/// A launch takes the turn before it writes its record, and a refusal that built nothing
/// releases the record before the turn is let go. A create that arrives in either window finds
/// the turn held and no record, and was answered with a conflict that is never retried.
#[test]
fn a_create_of_an_identity_whose_turn_is_held_with_no_record_is_asked_again() {
    let (backend, log) = TestBackend::new(Mode::Happy);
    let store = MemoryStateStore::new();
    let mut engine = Engine::with_state_store(backend, store.clone());
    let held = store.turn(&instance()).expect("another caller's turn");

    let create = engine.launch_machine(launch_request(operation('1'), instance()));
    assert_eq!(create.expect_err("the Instance is held"), LAUNCHING);
    let restore =
        engine.restore_machine(launch_request(operation('3'), instance()), &operation('a'));
    assert_eq!(restore.expect_err("the Instance is held"), LAUNCHING);
    assert!(
        !log.lock().expect("call log poisoned").contains(&"launch"),
        "nothing is launched without the turn"
    );

    drop(held);
    let restore =
        engine.restore_machine(launch_request(operation('3'), instance()), &operation('a'));
    assert_eq!(
        restore.expect_err("nothing was ever launched as this Instance"),
        ManagedFailure::State(ManagedStateError::MachineNotFound)
    );
    engine
        .launch_machine(launch_request(operation('1'), instance()))
        .expect("the same create is admitted once the turn is free");
}
