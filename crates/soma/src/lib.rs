#![doc = "Portable use-case orchestration and execution evidence for SOMA."]
#![forbid(unsafe_code)]

mod backend;
mod checkpoint_guest;
mod engine;
mod evidence;
mod fingerprint;
mod identity;
mod machine_name;
mod output;
mod receipt;
mod request;
mod state_store;

pub use backend::{
    Backend, BackendFailure, BackendFailureKind, CleanupObservation, CleanupReason, CleanupRequest,
    CleanupTimes, CommandEnd, CommandObservation, CommandTimes, ExecutionRequest, FileAnswer,
    FileCaller, FileEntry, FileKind, FileMetadata, FileObservation, FileOperation, FileRefusal,
    FileRequest, InspectionObservation, InspectionRequest, LaunchObservation, LaunchRequest,
    LaunchTimes, MAX_FILE_BYTES, MAX_GUEST_PATH_BYTES, MAX_PTY_CHUNK_BYTES, MAX_PTY_COLUMNS,
    MAX_PTY_ROWS, MAX_PTY_WAIT_MILLIS, PathRejected, PtyAnswer, PtyObservation, PtyOperation,
    PtyRefusal, PtyRejected, PtyRequest, ResolutionObservation, ResolutionRequest, SandboxLiveness,
    SuspendObservation, SuspendRequest, check_guest_path,
};
pub use checkpoint_guest::{CheckpointFlush, CheckpointGuest, CheckpointPrograms};
pub use engine::{
    DestroyMachineRequest, Engine, ExecuteMachineRequest, FailurePhase, FileMachineRequest,
    InspectMachineRequest, LaunchMachineRequest, LaunchSettlement, MachineDestroy,
    MachineExecution, MachineFile, MachineInspection, MachineLaunch, MachineListing, MachinePty,
    MachineRelease, MachineStop, MachineSuspend, ManagedFailure, ManagedStateError,
    PtyMachineRequest, ReplayEvidence, RunFailure, RunFailureKind, RunOutcome, SandboxEntry,
    SandboxPhase, StopMachineRequest, SuspendMachineRequest, TerminalCensus, UnreadableRecord,
    VolumeAttachment,
};
pub use evidence::{
    AssignedAddress, BackendKind, CleanupDisposition, CleanupEvidence, CleanupMethod,
    CommandStatus, DigestBinding, EffectiveNetwork, EffectivePortPublication, EffectiveShape,
    EvidenceClass, IsolationClass, MAX_ASSIGNED_ADDRESSES, MachineState, MeasurementBoundary,
    MeasurementClass, MeasurementClock, MeasurementOrigin, MeasurementTerminal, Milestone,
    MilestoneKind, NetworkAttachment, NetworkCleanupEvidence, Observation, ObservationUnavailable,
    OperationKind, PortActivationClass, PreparationClass, TerminalStatus, WorkloadEvidence,
    WorkloadIdentity,
};
pub use identity::{GenerationId, InstanceId, OperationId, RequestFingerprint};
pub use machine_name::MachineName;
pub use output::{
    CapturedOutput, ObservedOutput, OutputChannel, OutputMetadata, OutputSink, StreamMetadata,
};
pub use receipt::{ExecutionReceipt, ReceiptValidationError};
pub use request::{
    Capabilities, CommandContext, CpuTier, DirectCommand, DnsPolicy, EgressPolicy, ExecutionLimits,
    GuestAddressIntent, HostBind, HostPort, Ipv4AddressIntent, Ipv6AddressIntent,
    MAX_CONTEXT_FIELD_BYTES, MAX_DNS_SERVERS, MAX_ENVIRONMENT, MAX_PORT_PUBLICATIONS,
    MAX_STDIN_BYTES, MAX_USER_BYTES, MachineShape, NetworkPolicy, NetworkProfileId,
    NetworkProfileSelector, OciDigest, OciImage, OciPlatform, PortPublication, ProfileRevision,
    ProxyPolicy, ProxyProfileId, ProxyProfileSelector, RunRequest, TransportProtocol,
    ValidationError,
};
pub use state_store::{
    InstanceTurn, MAX_STATE_RECORD_BYTES, MemoryStateStore, StateRecord, StateRevision, StateStore,
    StateStoreFailure, StateStoreFailureKind, StoredState,
};
