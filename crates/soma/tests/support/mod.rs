mod backend;
mod gate;
mod network;
mod request;
mod terminal;

pub use backend::TestBackend;
pub use gate::CallGate;
pub use network::observed_network;
#[allow(
    unused_imports,
    reason = "each integration test selects a subset of shared request fixtures"
)]
pub use request::{run_request, run_request_with_output_limit};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(
    dead_code,
    reason = "fixture modes are selected by separate integration tests"
)]
pub enum Mode {
    Happy,
    LaunchFailure,
    CommandFailure,
    /// The machine will not take the command at all, before running anything.
    WorkloadRejected,
    /// The machine's turn did not come, so the command was refused with nothing sent.
    MachineBusy,
    /// The guest's agent cannot decode the command, so it was refused with nothing sent.
    GuestAgentOutdated,
    /// The backend delivers no command context, and refuses the command as unsupported.
    Unsupported,
    /// The backend delivers command contexts, and still answers the command as unsupported: its
    /// machine can no longer be served.
    SessionLost,
    /// A healthy backend of another kind than the one that launched the machines in the store.
    OtherBackend,
    /// The guest agent could not start the program, so no process ever ran.
    SpawnFailed,
    Timeout,
    /// The guest stopped the command because its output allowance ran out.
    OutputLimit,
    CommandIdentityMismatch,
    NonMonotonicCommand,
    CleanupFailure,
    /// The first cleanup fails part way; every later one succeeds.
    CleanupFailsOnce,
    /// The launch fails, and its rollback answers without having released everything.
    RollbackIncomplete,
    FailureTimeRegression,
    CleanupFailureTimeRegression,
    BinaryOutput,
    CombinedOutputOverflow,
    Signaled,
    GracefulFallback,
    UnverifiedNetworkDenial,
    /// Every call succeeds, but the backend reports the machine's host gone, as after its worker
    /// was killed.
    Crashed,
    /// The machine outlived the process that ran its command, and proves that the command is over.
    CommandOver,
    /// The machine outlived the process that ran its command, which it still runs.
    CommandStillRunning,
    /// The checkpoint a restore names is not there.
    CheckpointGone,
    /// The volume store is away the first time a start is settled, and then refuses for good.
    VolumeStoreAway,
}
