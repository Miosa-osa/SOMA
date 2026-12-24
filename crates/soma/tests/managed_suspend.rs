//! A managed suspension (ADR 0034): refused by a backend that cannot capture, which leaves the
//! Instance running and its record active; and completed by one that can, which ends the Instance
//! with an exact, replayable `Suspended` receipt.

#[path = "managed_suspend/owed.rs"]
mod owed;
#[path = "managed_suspend/replaced.rs"]
mod replaced;
mod support;
#[path = "managed_suspend/waiting.rs"]
mod waiting;

use std::{
    collections::VecDeque,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use soma::{
    Backend, BackendFailure, BackendFailureKind, BackendKind, CleanupObservation, CleanupRequest,
    CommandObservation, DestroyMachineRequest, DirectCommand, Engine, ExecuteMachineRequest,
    ExecutionLimits, ExecutionRequest, FileObservation, FileRequest, InspectionObservation,
    InspectionRequest, InstanceId, LaunchMachineRequest, LaunchObservation, LaunchRequest,
    MachineShape, ManagedFailure, ManagedStateError, OciImage, OperationId, PtyObservation,
    PtyRequest, ResolutionObservation, ResolutionRequest, SandboxLiveness, StateStore,
    StopMachineRequest, SuspendMachineRequest, SuspendObservation, SuspendRequest, TerminalStatus,
};
use support::{Mode, TestBackend};

/// The test backend, answering a suspension as a capturing backend would, or failing one with
/// the kind in `fails`.
struct Capturing {
    inner: TestBackend,
    fails: Option<BackendFailureKind>,
    /// The process ends while the suspension waits for the machine to serve it.
    dies_waiting: bool,
    /// How the next cleanups end, before any that succeeds.
    releases: VecDeque<Release>,
    /// Whether the Instance has published checkpoints on this host.
    checkpoints: Arc<AtomicBool>,
}

/// A cleanup that does not release the machine.
enum Release {
    Unconfirmed,
    /// The process asking for it ends before it has an answer.
    Dies,
}

impl Backend for Capturing {
    type PreparedWorkload = ();

    fn kind(&self) -> BackendKind {
        self.inner.kind()
    }
    fn resolve(
        &mut self,
        request: ResolutionRequest<'_>,
    ) -> Result<ResolutionObservation<()>, BackendFailure> {
        self.inner.resolve(request)
    }
    fn launch(
        &mut self,
        request: LaunchRequest<'_, ()>,
    ) -> Result<LaunchObservation, BackendFailure> {
        self.inner.launch(request)
    }
    fn execute(
        &mut self,
        request: ExecutionRequest<'_>,
    ) -> Result<CommandObservation, BackendFailure> {
        self.inner.execute(request)
    }
    fn file(&mut self, request: FileRequest<'_>) -> Result<FileObservation, BackendFailure> {
        self.inner.file(request)
    }
    fn pty(&mut self, request: PtyRequest<'_>) -> Result<PtyObservation, BackendFailure> {
        self.inner.pty(request)
    }
    fn liveness(&mut self, instance_id: &InstanceId) -> SandboxLiveness {
        self.inner.liveness(instance_id)
    }
    fn inspect(
        &mut self,
        request: InspectionRequest<'_>,
    ) -> Result<InspectionObservation, BackendFailure> {
        self.inner.inspect(request)
    }
    fn cleanup(
        &mut self,
        request: CleanupRequest<'_>,
    ) -> Result<CleanupObservation, BackendFailure> {
        let observed = self.inner.cleanup(request);
        match self.releases.pop_front() {
            None => observed,
            Some(Release::Unconfirmed) => {
                Err(BackendFailure::new(BackendFailureKind::CleanupFailure, 75))
            }
            Some(Release::Dies) => panic!("the process asking for the release died"),
        }
    }
    fn retains_stopped_checkpoint(&self, _instance: &InstanceId) -> Result<bool, BackendFailure> {
        Ok(self.checkpoints.load(Ordering::SeqCst))
    }
    fn suspend(
        &mut self,
        request: SuspendRequest<'_>,
    ) -> Result<SuspendObservation, BackendFailure> {
        assert_eq!(request.staging(), Path::new("/staging"));
        assert!(!self.dies_waiting, "the process died waiting");
        if let Some(kind) = self.fails {
            return Err(BackendFailure::new(kind, 0));
        }
        let begun = request.begin();
        begun.map_err(|kind| BackendFailure::new(kind, 0))?;
        Ok(SuspendObservation::Suspended)
    }
}

fn operation(digit: char) -> OperationId {
    OperationId::new(digit.to_string().repeat(32)).expect("operation")
}

fn launch<B: Backend<PreparedWorkload = ()>, S: StateStore>(
    engine: &mut Engine<B, S>,
) -> InstanceId {
    let instance = InstanceId::new("22222222222222222222222222222222").expect("instance");
    engine
        .launch_machine(LaunchMachineRequest::new(
            operation('1'),
            instance.clone(),
            OciImage::parse("node:22").expect("image"),
            MachineShape::new(1, 1_024, 8_192).expect("shape"),
        ))
        .expect("launch");
    instance
}

fn suspend(instance: &InstanceId, digit: char) -> SuspendMachineRequest {
    SuspendMachineRequest::new(
        operation(digit),
        instance.clone(),
        Path::new("/staging").to_path_buf(),
    )
}

#[test]
fn a_backend_that_cannot_capture_refuses_and_the_instance_keeps_running() {
    let (backend, calls) = TestBackend::new(Mode::Happy);
    let mut engine = Engine::new(backend);
    let instance = launch(&mut engine);

    let refused = engine
        .suspend_machine(&suspend(&instance, '5'))
        .expect_err("refused");
    assert_eq!(
        refused,
        ManagedFailure::Backend(BackendFailureKind::Unsupported)
    );
    // The record is active again: the Instance still runs commands and can be destroyed.
    engine
        .execute_machine(ExecuteMachineRequest::new(
            operation('6'),
            instance.clone(),
            DirectCommand::new("/usr/local/bin/node", ["--version"]).expect("command"),
            ExecutionLimits::new(30_000, 16 * 1024 * 1024).expect("limits"),
        ))
        .expect("still runs");
    let destroyed = engine
        .destroy_machine(DestroyMachineRequest::new(operation('7'), instance))
        .expect("destroy");
    assert_eq!(
        destroyed.receipt().terminal_status(),
        &TerminalStatus::Destroyed
    );
    assert_eq!(
        *calls.lock().expect("call log poisoned"),
        ["resolve", "launch", "execute", "cleanup"]
    );
}

#[test]
fn a_suspended_instance_ends_with_a_replayable_suspended_receipt() {
    let (backend, calls) = TestBackend::new(Mode::Happy);
    let mut engine = Engine::new(Capturing {
        inner: backend,
        fails: None,
        dies_waiting: false,
        checkpoints: Arc::default(),
        releases: VecDeque::new(),
    });
    let instance = launch(&mut engine);

    let first = engine
        .suspend_machine(&suspend(&instance, '5'))
        .expect("suspend");
    let replay = engine
        .suspend_machine(&suspend(&instance, '5'))
        .expect("replay");
    assert_eq!(first, replay);
    assert_eq!(
        first.receipt().terminal_status(),
        &TerminalStatus::Suspended
    );
    // The Instance is over: a resume is a new Instance, so this one runs nothing more.
    let after = engine
        .execute_machine(ExecuteMachineRequest::new(
            operation('6'),
            instance,
            DirectCommand::new("/usr/local/bin/node", ["--version"]).expect("command"),
            ExecutionLimits::new(30_000, 16 * 1024 * 1024).expect("limits"),
        ))
        .expect_err("ended");
    assert_eq!(
        after,
        ManagedFailure::State(ManagedStateError::MachineStopped)
    );
    // Captured once, then cleaned up once; the replay touched nothing.
    assert_eq!(
        *calls.lock().expect("call log poisoned"),
        ["resolve", "launch", "cleanup"]
    );
}

/// The machine served another request for the whole wait, so the guest was told nothing.
#[test]
fn a_suspension_whose_turn_never_came_leaves_the_instance_running() {
    let (backend, calls) = TestBackend::new(Mode::Happy);
    let mut engine = Engine::new(Capturing {
        inner: backend,
        fails: Some(BackendFailureKind::MachineBusy),
        dies_waiting: false,
        checkpoints: Arc::default(),
        releases: VecDeque::new(),
    });
    let instance = launch(&mut engine);

    let refused = engine
        .suspend_machine(&suspend(&instance, '5'))
        .expect_err("refused");
    assert_eq!(
        refused,
        ManagedFailure::Backend(BackendFailureKind::MachineBusy)
    );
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

/// A failed suspension has nothing to resume, so a stop must not answer with its failed receipt.
#[test]
fn an_instance_whose_suspension_failed_can_still_be_stopped() {
    let (backend, calls) = TestBackend::new(Mode::Happy);
    let mut engine = Engine::new(Capturing {
        inner: backend,
        fails: Some(BackendFailureKind::Unavailable),
        dies_waiting: false,
        checkpoints: Arc::default(),
        releases: VecDeque::new(),
    });
    let instance = launch(&mut engine);

    let failed = engine
        .suspend_machine(&suspend(&instance, '5'))
        .expect("the cleanup completes");
    assert_eq!(failed.receipt().terminal_status(), &TerminalStatus::Failed);

    let stopped = engine
        .stop_machine(StopMachineRequest::new(operation('6'), instance))
        .expect("stop");
    assert_eq!(
        stopped.receipt().terminal_status(),
        &TerminalStatus::Stopped
    );
    assert_eq!(
        *calls.lock().expect("call log poisoned"),
        ["resolve", "launch", "cleanup"]
    );
}
