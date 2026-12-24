//! Suspending and resuming through the functions the runtime uses, over a real suspension store,
//! with an in-memory state store and the engine's test backend: none is built, and all are small.

use std::{fs, thread, time::Duration};

use soma::{
    Backend, BackendFailure, BackendFailureKind, BackendKind, CleanupObservation, CleanupRequest,
    CommandObservation, DestroyMachineRequest, Engine, ExecutionRequest, FileObservation,
    FileRequest, InspectionObservation, InspectionRequest, InstanceId, LaunchMachineRequest,
    LaunchObservation, LaunchRequest, MachineShape, ManagedFailure, ManagedStateError,
    MemoryStateStore, OciImage, OperationId, PtyObservation, PtyRequest, ResolutionObservation,
    ResolutionRequest, RunFailureKind, SandboxLiveness, StateStoreFailureKind, SuspendObservation,
};

use super::super::{resume, settle_interrupted, suspend};
use crate::{
    ResumeRequest, SuspendRequest, Suspended, SuspensionFailure,
    suspension::{Mark, Suspensions, suspension_id},
};

mod incomplete;
mod lost;
#[allow(
    dead_code,
    unused_imports,
    unreachable_pub,
    reason = "the engine's test backend is shared whole and these tests use part of it"
)]
#[path = "../../../../../../soma/tests/support/mod.rs"]
mod support;

use support::{Mode, TestBackend};

/// The engine's test backend, staging three small members for a suspension or failing it.
struct Capturing(TestBackend, Option<BackendFailureKind>);

impl Backend for Capturing {
    type PreparedWorkload = ();

    fn kind(&self) -> BackendKind {
        self.0.kind()
    }
    fn resolve(
        &mut self,
        request: ResolutionRequest<'_>,
    ) -> Result<ResolutionObservation<()>, BackendFailure> {
        self.0.resolve(request)
    }
    fn launch(
        &mut self,
        request: LaunchRequest<'_, ()>,
    ) -> Result<LaunchObservation, BackendFailure> {
        self.0.launch(request)
    }
    fn execute(
        &mut self,
        request: ExecutionRequest<'_>,
    ) -> Result<CommandObservation, BackendFailure> {
        self.0.execute(request)
    }
    fn file(&mut self, request: FileRequest<'_>) -> Result<FileObservation, BackendFailure> {
        self.0.file(request)
    }
    fn pty(&mut self, request: PtyRequest<'_>) -> Result<PtyObservation, BackendFailure> {
        self.0.pty(request)
    }
    fn liveness(&mut self, instance_id: &InstanceId) -> SandboxLiveness {
        self.0.liveness(instance_id)
    }
    fn inspect(
        &mut self,
        request: InspectionRequest<'_>,
    ) -> Result<InspectionObservation, BackendFailure> {
        self.0.inspect(request)
    }
    fn cleanup(
        &mut self,
        request: CleanupRequest<'_>,
    ) -> Result<CleanupObservation, BackendFailure> {
        self.0.cleanup(request)
    }
    fn suspend(
        &mut self,
        request: soma::SuspendRequest<'_>,
    ) -> Result<SuspendObservation, BackendFailure> {
        for name in ["memory.raw", "overlay.raw", "state.somasnap"] {
            fs::write(request.staging().join(name), b"member").expect("member");
        }
        let failed = self.1.map(|kind| Err(BackendFailure::new(kind, 1)));
        failed.unwrap_or(Ok(SuspendObservation::Suspended))
    }
}

type Runtime = Engine<Capturing, MemoryStateStore>;

fn engine(backend: TestBackend, store: &MemoryStateStore) -> Runtime {
    Engine::with_state_store(Capturing(backend, None), store.clone())
}

fn happy(store: &MemoryStateStore) -> Runtime {
    engine(TestBackend::new(Mode::Happy).0, store)
}

fn operation(digit: char) -> OperationId {
    OperationId::new(digit.to_string().repeat(32)).expect("operation")
}

fn instance(digit: char) -> InstanceId {
    InstanceId::new(digit.to_string().repeat(32)).expect("instance")
}

fn image() -> OciImage {
    OciImage::parse("node:22").expect("image")
}

fn suspend_request(of: char, under: char) -> SuspendRequest {
    SuspendRequest {
        operation_id: operation(under),
        instance_id: instance(of),
        tenant: "tenant".to_owned(),
        image: Some(image()),
        retention_secs: 600,
    }
}

fn launch<S: soma::StateStore>(engine: &mut Engine<Capturing, S>, digit: char) {
    let shape = MachineShape::new(1, 16, 16).expect("shape");
    let request = LaunchMachineRequest::new(operation(digit), instance(digit), image(), shape);
    engine.launch_machine(request).expect("launch");
}

fn suspended(engine: &mut Runtime, suspensions: &Suspensions, of: char, under: char) -> Suspended {
    launch(engine, of);
    suspend(engine, suspensions, &suspend_request(of, under)).expect("suspended")
}

fn resuming(suspension: &Suspended, attempt: char) -> ResumeRequest {
    ResumeRequest {
        operation_id: operation(attempt),
        instance_id: instance(attempt),
        suspension_id: suspension.suspension_id.clone(),
        image: None,
        keep_alive: false,
    }
}

fn is_busy<T>(result: &Result<T, SuspensionFailure>) -> bool {
    matches!(
        result,
        Err(SuspensionFailure::Managed(ManagedFailure::Backend(
            BackendFailureKind::ResourceConflict
        )))
    )
}

/// The first answer named a random identity nobody else was told, and every repeat staged another
/// empty one and failed to seal it, so the sealed state was out of reach until it expired.
#[test]
fn a_suspension_whose_answer_was_lost_is_answered_again_and_resumes() {
    let root = tempfile::tempdir().expect("root");
    let suspensions = Suspensions::at(root.path());
    let mut engine = happy(&MemoryStateStore::new());
    let first = suspended(&mut engine, &suspensions, 'a', 'b');

    let mut request = suspend_request('a', 'b');
    let again = suspend(&mut engine, &suspensions, &request).expect("answered again");
    assert_eq!(again.suspension_id, first.suspension_id);
    assert_eq!(again.expires_unix, first.expires_unix);
    assert_eq!(again.sealed_bytes, 18);
    assert_eq!(again.receipt, first.receipt);

    // Expired and not swept yet, it can no longer be resumed.
    let id = suspension_id(&request);
    assert!(matches!(
        suspensions.sealed(id, &request, &first.receipt, first.expires_unix),
        Err(SuspensionFailure::Expired)
    ));
    request.tenant = "other".to_owned();
    assert!(matches!(
        suspend(&mut engine, &suspensions, &request),
        Err(SuspensionFailure::Unknown)
    ));
    resume(&mut engine, &suspensions, &resuming(&again, 'c')).expect("resumed");
    assert!(matches!(
        suspend(&mut engine, &suspensions, &suspend_request('a', 'b')),
        Err(SuspensionFailure::Store(_))
    ));
}

/// A repeat that arrives while the first attempt still stages its members must not remove them,
/// and one that would seal over a Suspension still held reads nothing.
#[test]
fn a_suspension_under_an_identity_in_use_is_refused_with_nothing_touched() {
    let root = tempfile::tempdir().expect("root");
    let suspensions = Suspensions::at(root.path());
    let mut engine = happy(&MemoryStateStore::new());
    launch(&mut engine, 'a');
    let request = suspend_request('a', 'b');

    let staging = suspensions.stage(suspension_id(&request)).expect("staged");
    let member = staging.path().join("memory.raw");
    fs::write(&member, b"member").expect("member");
    assert!(matches!(
        suspend(&mut engine, &suspensions, &request),
        Err(SuspensionFailure::Managed(ManagedFailure::StateStore(
            StateStoreFailureKind::Conflict
        )))
    ));
    assert!(member.exists(), "the first attempt keeps what it staged");
    drop(staging);

    let first = suspend(&mut engine, &suspensions, &request).expect("suspended");
    let destroy = DestroyMachineRequest::new(operation('d'), instance('a'));
    engine.destroy_machine(destroy).expect("destroy");
    launch(&mut engine, 'a');
    assert!(matches!(
        suspend(&mut engine, &suspensions, &request),
        Err(SuspensionFailure::Managed(ManagedFailure::State(
            ManagedStateError::OperationConflict
        )))
    ));
    resume(&mut engine, &suspensions, &resuming(&first, 'c')).expect("the first is whole");
}

/// The resume of a second Suspension reused the operation and Instance the first one was resumed
/// under. It was answered with the first one's machine, and the second one was destroyed.
#[test]
fn a_resume_under_the_identity_of_another_keeps_its_suspension() {
    let root = tempfile::tempdir().expect("root");
    let suspensions = Suspensions::at(root.path());
    let mut engine = happy(&MemoryStateStore::new());
    let first = suspended(&mut engine, &suspensions, 'a', 'b');
    let second = suspended(&mut engine, &suspensions, 'c', 'b');
    resume(&mut engine, &suspensions, &resuming(&first, 'd')).expect("resumed");

    let reused = resuming(&second, 'd');
    assert!(matches!(
        resume(&mut engine, &suspensions, &reused),
        Err(SuspensionFailure::Managed(ManagedFailure::State(
            ManagedStateError::MachineAlreadyExists
        )))
    ));
    // Nor does a mark that a crash left before that refusal read the first one's machine as its
    // own when the store is recovered.
    let mut claim = suspensions.claim_for(&reused).expect("claim");
    claim.write(&Mark::of(&reused)).expect("marked");
    drop(claim);
    settle_interrupted(&mut engine, &suspensions);
    assert!(suspensions.header(&second.suspension_id).is_ok());
}

/// The backend answered with a resumed machine, and a destroy that had stopped waiting kept it
/// from being published. Its guest ran from the suspended memory, so nothing else may.
#[test]
fn a_resume_claimed_after_its_machine_ran_does_not_free_the_suspension() {
    let root = tempfile::tempdir().expect("root");
    let suspensions = Suspensions::at(root.path());
    let store = MemoryStateStore::new();
    let mut engine = happy(&store);
    let suspension = suspended(&mut engine, &suspensions, 'a', 'b');

    let (gated, gate) = TestBackend::new(Mode::Happy).0.with_launch_gate();
    let resumer = {
        let (store, request) = (store.clone(), resuming(&suspension, 'c'));
        let suspensions = Suspensions::at(root.path());
        thread::spawn(move || resume(&mut self::engine(gated, &store), &suspensions, &request))
    };
    gate.wait_until_started();
    engine.bound_termination_wait(Duration::from_millis(60));
    engine
        .destroy_machine(DestroyMachineRequest::new(operation('d'), instance('c')))
        .expect_err("the resume holds the Instance");
    gate.release();
    let Err(SuspensionFailure::Managed(ManagedFailure::Operation(failure))) =
        resumer.join().expect("resumer joins")
    else {
        panic!("the claimed resume answers with its receipt");
    };
    assert_eq!(failure.kind(), RunFailureKind::LaunchClaimed);
    settle_interrupted(&mut engine, &suspensions);
    assert!(is_busy(&resume(
        &mut engine,
        &suspensions,
        &resuming(&suspension, 'e')
    )));
}

/// The backend refused the resume before it answered with a machine, so another one may follow.
#[test]
fn a_resume_the_backend_refused_leaves_the_suspension_whole() {
    let root = tempfile::tempdir().expect("root");
    let suspensions = Suspensions::at(root.path());
    let store = MemoryStateStore::new();
    let mut engine = happy(&store);
    let suspension = suspended(&mut engine, &suspensions, 'a', 'b');

    let mut failing = self::engine(TestBackend::new(Mode::LaunchFailure).0, &store);
    resume(&mut failing, &suspensions, &resuming(&suspension, 'c')).expect_err("refused");
    resume(&mut engine, &suspensions, &resuming(&suspension, 'd')).expect("resumed");
}
