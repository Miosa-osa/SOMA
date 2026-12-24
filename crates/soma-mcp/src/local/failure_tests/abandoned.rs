//! A sandbox whose command was abandoned by the process running it, built on the real engine.
//!
//! The engine decides what a stop or a command finds there, so the tests that read this take
//! their failures from it rather than naming a failure kind and reading the table back.

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use soma::{
    Backend, BackendFailure, BackendFailureKind, BackendKind, CleanupEvidence, CleanupMethod,
    CleanupObservation, CleanupTimes, CommandObservation, DigestBinding, DirectCommand, DnsPolicy,
    EffectiveNetwork, EffectiveShape, EgressPolicy, Engine, ExecuteMachineRequest, ExecutionLimits,
    FileObservation, InspectionObservation, InstanceId, IsolationClass, LaunchMachineRequest,
    LaunchObservation, LaunchTimes, MachineShape, MemoryStateStore, NetworkAttachment, Observation,
    OciDigest, OciImage, OciPlatform, OperationId, PortActivationClass, PreparationClass,
    PtyObservation, ResolutionObservation, SandboxLiveness, WorkloadIdentity,
};

pub(super) type AbandonedEngine = Engine<DyingBackend, MemoryStateStore>;

/// A backend whose every call succeeds, except that the process dies inside its one command.
#[derive(Clone)]
pub(super) struct DyingBackend {
    died: Arc<AtomicBool>,
}

fn refused<T>() -> Result<T, BackendFailure> {
    Err(BackendFailure::new(BackendFailureKind::Unsupported, 1))
}

impl Backend for DyingBackend {
    type PreparedWorkload = ();

    fn kind(&self) -> BackendKind {
        BackendKind::MacosVirtualization
    }

    fn resolve(
        &mut self,
        request: soma::ResolutionRequest<'_>,
    ) -> Result<ResolutionObservation<()>, BackendFailure> {
        let digest = OciDigest::parse(format!("sha256:{}", "a".repeat(64))).expect("a digest");
        Ok(ResolutionObservation::new(
            request.operation_id().clone(),
            request.source_fingerprint().clone(),
            WorkloadIdentity::new(digest, OciPlatform::linux_arm64(), None),
            (),
            10,
        ))
    }

    fn launch(
        &mut self,
        request: soma::LaunchRequest<'_, ()>,
    ) -> Result<LaunchObservation, BackendFailure> {
        // The launch below asks for no network, and this is that request observed.
        let network = EffectiveNetwork::new(
            Observation::Observed(NetworkAttachment::Detached),
            Observation::Observed(EgressPolicy::Denied),
            Observation::Observed(DnsPolicy::Denied),
            Observation::Observed(Vec::new()),
            Observation::Observed(Vec::new()),
            Observation::Observed(PortActivationClass::NotApplicable),
        )
        .expect("valid network evidence");
        Ok(LaunchObservation::new(
            request.operation_id().clone(),
            request.instance_id().clone(),
            request.workload().clone(),
            BackendKind::MacosVirtualization,
            IsolationClass::HardwareVirtualMachine,
            PreparationClass::OnDemand,
            DigestBinding::ObservedOnly,
            EffectiveShape::fully_observed(request.shape()),
            network,
            LaunchTimes::new(20, 30, 40),
        ))
    }

    /// Unwinds as a killed process would leave things: the command recorded as running, and
    /// nothing recorded about how it ended.
    fn execute(
        &mut self,
        _request: soma::ExecutionRequest<'_>,
    ) -> Result<CommandObservation, BackendFailure> {
        self.died.store(true, Ordering::SeqCst);
        std::panic::resume_unwind(Box::new("the process running the command died"));
    }

    fn file(&mut self, _request: soma::FileRequest<'_>) -> Result<FileObservation, BackendFailure> {
        refused()
    }

    fn pty(&mut self, _request: soma::PtyRequest<'_>) -> Result<PtyObservation, BackendFailure> {
        refused()
    }

    fn liveness(&mut self, _instance_id: &InstanceId) -> SandboxLiveness {
        SandboxLiveness::Live
    }

    fn inspect(
        &mut self,
        _request: soma::InspectionRequest<'_>,
    ) -> Result<InspectionObservation, BackendFailure> {
        refused()
    }

    fn cleanup(
        &mut self,
        request: soma::CleanupRequest<'_>,
    ) -> Result<CleanupObservation, BackendFailure> {
        Ok(CleanupObservation::new(
            request.operation_id().clone(),
            request.instance_id().clone(),
            CleanupEvidence::complete_owned_machine().with_method(CleanupMethod::Forced),
            CleanupTimes::new(70, 80),
        ))
    }
}

pub(super) fn operation(digit: char) -> OperationId {
    OperationId::new(digit.to_string().repeat(32)).expect("an operation identity")
}

pub(super) fn instance() -> InstanceId {
    InstanceId::new("2".repeat(32)).expect("an instance identity")
}

/// The command the first process never finished.
pub(super) fn abandoned_command() -> ExecuteMachineRequest {
    ExecuteMachineRequest::new(
        operation('4'),
        instance(),
        DirectCommand::new("/usr/local/bin/node", ["--version"]).expect("a command"),
        ExecutionLimits::new(30_000, 1_048_576).expect("limits"),
    )
}

/// A second process's engine over the state a first one left when it died inside a command.
pub(super) fn engine_after_an_abandoned_command() -> AbandonedEngine {
    let backend = DyingBackend {
        died: Arc::new(AtomicBool::new(false)),
    };
    let store = MemoryStateStore::new();
    let mut first = Engine::with_state_store(backend.clone(), store.clone());
    first
        .launch_machine(LaunchMachineRequest::new(
            operation('1'),
            instance(),
            OciImage::parse("node:22").expect("an image"),
            MachineShape::new(1, 1_024, 8_192).expect("a shape"),
        ))
        .expect("the launch succeeds");
    let died = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        drop(first.execute_machine(abandoned_command()));
    }));
    assert!(
        died.is_err() && backend.died.load(Ordering::SeqCst),
        "the first process died inside the command"
    );
    Engine::with_state_store(backend, store)
}
