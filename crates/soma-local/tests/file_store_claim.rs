//! A destroy behind a launch, with the Instance turn the file store keeps.
//!
//! The engine's own tests of this use the in-memory store, whose turn is a condition variable.
//! The file store's is an advisory lock asked for again every few milliseconds, and the destroy
//! that claims asks for it in slices, so this drives the engine over the store production uses.
//! The backend is the engine's test double: no machine is built.

use std::{
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use soma::{
    DestroyMachineRequest, Engine, InstanceId, LaunchMachineRequest, MachineShape, ManagedFailure,
    OciImage, OperationId, RunFailureKind, StateStoreFailureKind, TerminalStatus,
};
use soma_local::FileStateStore;

#[allow(
    dead_code,
    unused_imports,
    reason = "the engine's test backend is shared whole and this test uses its launch gate only"
)]
#[path = "../../soma/tests/support/mod.rs"]
mod support;

use support::{Mode, TestBackend};

static NEXT_ROOT: AtomicU64 = AtomicU64::new(0);

struct TempRoot(PathBuf);

impl TempRoot {
    fn new() -> Self {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let unique = NEXT_ROOT.fetch_add(1, Ordering::Relaxed);
        Self(std::env::temp_dir().join(format!(
            "soma-claim-{}-{stamp}-{unique}",
            std::process::id()
        )))
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn operation(digit: char) -> OperationId {
    OperationId::new(digit.to_string().repeat(32)).expect("operation")
}

fn instance() -> InstanceId {
    InstanceId::new("22222222222222222222222222222222").expect("instance")
}

fn create(digit: char) -> LaunchMachineRequest {
    LaunchMachineRequest::new(
        operation(digit),
        instance(),
        OciImage::parse("node:22").expect("image"),
        MachineShape::new(1, 1_024, 8_192).expect("shape"),
    )
}

/// Each engine opens the state root itself, as each process of a host does, so the turn they
/// contend for is the lock file and nothing held in memory.
fn engine(backend: TestBackend, root: &TempRoot) -> Engine<TestBackend, FileStateStore> {
    Engine::with_state_store(
        backend,
        FileStateStore::open(&root.0).expect("open the store"),
    )
}

#[test]
fn a_destroy_that_gives_up_behind_a_launch_claims_it_through_the_file_store() {
    let root = TempRoot::new();
    let (backend, calls) = TestBackend::new(Mode::Happy);
    let (launching, gate) = backend.clone().with_launch_gate();
    let launcher = {
        let mut engine = engine(launching, &root);
        thread::spawn(move || engine.launch_machine(create('1')))
    };
    gate.wait_until_started();

    let mut engine = engine(backend, &root);
    engine.bound_termination_wait(Duration::from_millis(120));
    let destroy = || DestroyMachineRequest::new(operation('2'), instance());
    assert_eq!(
        engine
            .destroy_machine(destroy())
            .expect_err("the launch holds the lock"),
        ManagedFailure::StateStore(StateStoreFailureKind::Conflict)
    );
    assert!(
        !calls
            .lock()
            .expect("call log poisoned")
            .contains(&"cleanup"),
        "nothing is released under a launch"
    );

    gate.release();
    let Err(ManagedFailure::Operation(unpublished)) = launcher.join().expect("launcher joins")
    else {
        panic!("the launch published a machine a destroy had claimed");
    };
    assert_eq!(unpublished.kind(), RunFailureKind::LaunchClaimed);
    let destroyed = engine.destroy_machine(destroy()).expect("destroy");
    assert_eq!(
        destroyed.receipt().terminal_status(),
        &TerminalStatus::Destroyed
    );
    engine
        .launch_machine(create('3'))
        .expect("a new create takes the destroyed identity");
}
