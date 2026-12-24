use crate::MemoryStateStore;

mod machine_state;
mod managed;
mod managed_execute;
mod managed_file;
mod managed_inspection;
mod managed_launch;
mod managed_list;
mod managed_pty;
mod managed_receipt;
mod managed_release;
mod managed_state;
mod managed_suspend;
mod managed_termination;
mod managed_types;
mod run;
mod run_cleanup;
mod run_evidence;
mod run_types;

pub use managed::{ManagedFailure, ManagedStateError, ReplayEvidence};
pub use managed_file::{FileMachineRequest, MachineFile};
pub use managed_launch::LaunchSettlement;
pub use managed_list::{MachineListing, SandboxEntry, SandboxPhase, UnreadableRecord};
pub use managed_pty::{MachinePty, PtyMachineRequest};
pub use managed_release::{MachineRelease, TerminalCensus};
pub use managed_suspend::{MachineSuspend, SuspendMachineRequest};
pub use managed_types::{
    DestroyMachineRequest, ExecuteMachineRequest, InspectMachineRequest, LaunchMachineRequest,
    MachineDestroy, MachineExecution, MachineInspection, MachineLaunch, MachineStop,
    StopMachineRequest, VolumeAttachment,
};
pub use run_types::{FailurePhase, RunFailure, RunFailureKind, RunOutcome};

pub struct Engine<B, S = MemoryStateStore> {
    backend: B,
    state: S,
    /// How long a stop, a destroy or a suspension waits for the Instance turn; `None` waits for it.
    termination_wait: Option<std::time::Duration>,
}

impl<B> Engine<B, MemoryStateStore> {
    #[must_use]
    pub fn new(backend: B) -> Self {
        Self::with_state_store(backend, MemoryStateStore::new())
    }
}

impl<B, S> Engine<B, S> {
    #[must_use]
    pub const fn with_state_store(backend: B, state: S) -> Self {
        Self {
            backend,
            state,
            termination_wait: None,
        }
    }

    /// The backend this engine drives, for a caller that asks it about a capability before any
    /// launch depends on the answer.
    #[must_use]
    pub const fn backend(&self) -> &B {
        &self.backend
    }
}
