use crate::{BackendKind, InstanceId};

mod cleanup;
mod execution;
mod failure;
mod file;
mod inspection;
mod launch;
mod liveness;
mod pty;
mod resolution;
mod suspend;

pub use cleanup::{CleanupObservation, CleanupReason, CleanupRequest, CleanupTimes};
pub use execution::{CommandObservation, CommandTimes, ExecutionRequest};
pub use failure::{BackendFailure, BackendFailureKind};
pub use file::{
    FileAnswer, FileCaller, FileEntry, FileKind, FileMetadata, FileObservation, FileOperation,
    FileRefusal, FileRequest, MAX_FILE_BYTES, MAX_GUEST_PATH_BYTES, PathRejected, check_guest_path,
};
pub use liveness::{CommandEnd, SandboxLiveness};
pub use pty::{
    MAX_PTY_CHUNK_BYTES, MAX_PTY_COLUMNS, MAX_PTY_ROWS, MAX_PTY_WAIT_MILLIS, PtyAnswer,
    PtyObservation, PtyOperation, PtyRefusal, PtyRejected, PtyRequest,
};
pub use suspend::{SuspendObservation, SuspendRequest};

pub(crate) use inspection::InspectionObservationParts;
pub use inspection::{InspectionObservation, InspectionRequest};
pub(crate) use launch::LaunchObservationParts;
pub use launch::{LaunchObservation, LaunchRequest, LaunchTimes};
pub use resolution::{ResolutionObservation, ResolutionRequest};

/// Supplies capability-gated execution observations to the portable facade.
///
/// Implementing this trait does not certify a backend and does not turn its observations into
/// cryptographic or hardware attestation.
/// Receipts produced from this seam remain basic backend-reported evidence.
pub trait Backend: Send {
    type PreparedWorkload: Send;

    fn kind(&self) -> BackendKind;

    /// Resolves a mutable OCI reference to an exact workload identity.
    ///
    /// # Errors
    ///
    /// Returns a typed backend failure when resolution cannot produce trustworthy evidence.
    fn resolve(
        &mut self,
        request: ResolutionRequest<'_>,
    ) -> Result<ResolutionObservation<Self::PreparedWorkload>, BackendFailure>;

    /// Launches an admitted workload and reports the effective isolation and shape.
    ///
    /// # Errors
    ///
    /// Returns a typed backend failure when launch or observation fails.
    fn launch(
        &mut self,
        request: LaunchRequest<'_, Self::PreparedWorkload>,
    ) -> Result<LaunchObservation, BackendFailure>;

    /// Takes this host's exclusive recoverable launch lease for the Instance.
    /// # Errors
    /// Returns a typed refusal if restore is unavailable or another request owns the lease.
    fn acquire_restore(
        &self,
        _instance: &InstanceId,
    ) -> Result<Box<dyn std::any::Any + Send>, BackendFailure> {
        Err(BackendFailure::new(
            crate::BackendFailureKind::Unsupported,
            0,
        ))
    }

    /// Starts a Machine with its certified workspace disk, holding the Instance launch lease.
    /// # Errors
    /// Returns a typed refusal when the backend cannot prove a leased workspace start.
    fn launch_workspace(
        &mut self,
        _request: LaunchRequest<'_, Self::PreparedWorkload>,
        _lease: &(dyn std::any::Any + Send),
    ) -> Result<LaunchObservation, BackendFailure> {
        Err(BackendFailure::new(
            crate::BackendFailureKind::Unsupported,
            0,
        ))
    }

    /// Whether a checkpoint can be opened, asked before the record a restore replaces is changed.
    ///
    /// The caller holds the restore lease until the launch ends, so what is answered stays true.
    /// # Errors
    /// Returns what the launch would refuse such a checkpoint with. Nothing was changed.
    fn check_checkpoint(
        &self,
        _instance: &InstanceId,
        _checkpoint: &crate::OperationId,
        _generation: Option<&crate::GenerationId>,
    ) -> Result<(), BackendFailure> {
        Ok(())
    }

    /// Launches from a published checkpoint.
    ///
    /// A source Instance denotes a fork into the requested destination; its absence denotes
    /// recovery of the original stopped Instance.
    /// # Errors
    /// Backends that cannot prove checkpoint restoration refuse the operation.
    fn launch_checkpoint(
        &mut self,
        _request: LaunchRequest<'_, Self::PreparedWorkload>,
        _checkpoint: &crate::OperationId,
        _fork_source: Option<&InstanceId>,
        _lease: &(dyn std::any::Any + Send),
    ) -> Result<LaunchObservation, BackendFailure> {
        Err(BackendFailure::new(
            crate::BackendFailureKind::Unsupported,
            0,
        ))
    }

    /// Reconciles backend storage for an exact unfinished same-Instance checkpoint launch.
    ///
    /// The caller holds the restore lease and has confirmed worker teardown.
    /// # Errors
    /// Returns a backend failure if its storage state cannot be reconciled safely.
    fn reconcile_checkpoint_launch(
        &mut self,
        _instance: &InstanceId,
        _operation: &crate::OperationId,
        _checkpoint: &crate::OperationId,
        _generation: Option<&crate::GenerationId>,
    ) -> Result<(), BackendFailure> {
        Ok(())
    }

    /// Reverts backend storage a same-Instance checkpoint launch left, when its Instance is
    /// destroyed and no repeat of that launch will reconcile it.
    ///
    /// The checkpoint may be gone already, so only the operation names the launch. The caller
    /// holds the Instance turn, which a launch holds until it answers, and has confirmed worker
    /// teardown. An operation that staged nothing succeeds.
    /// # Errors
    /// Returns [`BackendFailureKind::VolumeBusy`] when the same call may succeed later: the
    /// destroy is then refused and its record kept, so that it is asked again. Any other failure
    /// is final, and the Instance is destroyed with something left.
    fn settle_checkpoint_launch(
        &mut self,
        _instance: &InstanceId,
        _operation: &crate::OperationId,
    ) -> Result<(), BackendFailure> {
        Ok(())
    }

    /// Says that a same-Instance checkpoint launch is recorded as running, so what its storage
    /// replaced is superseded. A backend that never hears of it keeps that.
    fn checkpoint_launch_recorded(
        &mut self,
        _instance: &InstanceId,
        _operation: &crate::OperationId,
        _checkpoint: &crate::OperationId,
        _generation: Option<&crate::GenerationId>,
    ) {
    }

    /// Whether checkpoints this ended Instance published, of whatever Generation, are still held.
    /// # Errors
    /// Backends with checkpoint storage report a typed failure when they cannot inspect it.
    fn retains_stopped_checkpoint(&self, _instance: &InstanceId) -> Result<bool, BackendFailure> {
        Ok(false)
    }

    /// Executes one bounded direct command in an exact Instance.
    ///
    /// # Errors
    ///
    /// Returns a typed backend failure when command execution cannot be observed.
    fn execute(
        &mut self,
        request: ExecutionRequest<'_>,
    ) -> Result<CommandObservation, BackendFailure>;

    /// Executes one command and reports each output chunk to `sink` while it runs.
    ///
    /// The default executes the command to its end and then replays the retained output, so
    /// every backend answers a streaming request. A backend that can observe output as the
    /// guest produces it overrides this. Either way the returned observation is the complete
    /// one `execute` returns, and the chunks delivered add up to its output.
    ///
    /// # Errors
    ///
    /// Returns the typed backend failure `execute` returns.
    fn execute_streaming(
        &mut self,
        request: ExecutionRequest<'_>,
        sink: crate::OutputSink<'_>,
    ) -> Result<CommandObservation, BackendFailure> {
        let observation = self.execute(request)?;
        observation.output().replay(sink);
        Ok(observation)
    }

    /// Performs one bounded filesystem operation inside an exact Instance.
    ///
    /// A backend that holds no machine a later call could address cannot serve this, and says so
    /// with [`BackendFailureKind::Unsupported`] rather than inventing an answer.
    ///
    /// # Errors
    ///
    /// Returns a typed backend failure when the operation cannot be performed or observed. A
    /// filesystem cause the guest reported is not a failure: it is carried back as
    /// [`FileAnswer::Refused`], because the operation was performed and the guest declined it.
    fn file(&mut self, request: FileRequest<'_>) -> Result<FileObservation, BackendFailure>;

    /// Performs one bounded terminal operation inside an exact Instance.
    ///
    /// A backend that holds no machine a later call could address cannot serve this, and says so
    /// with [`BackendFailureKind::Unsupported`] rather than inventing an answer.
    ///
    /// # Errors
    ///
    /// Returns a typed backend failure when the operation cannot be performed or observed. A
    /// cause the guest reported is not a failure: it is carried back as [`PtyAnswer::Refused`],
    /// because the operation was performed and the guest declined it.
    fn pty(&mut self, request: PtyRequest<'_>) -> Result<PtyObservation, BackendFailure>;

    /// Whether this backend delivers a command's context: its environment, working directory,
    /// user and standard input.
    ///
    /// A backend that does not answers `false`, and refuses a command that carries one as
    /// [`BackendFailureKind::Unsupported`] before it addresses the machine, so the engine keeps
    /// the sandbox. From a backend that does deliver one, the same failure says the machine can
    /// no longer be served, whatever the command carried, and the sandbox is released.
    fn delivers_command_context(&self) -> bool {
        true
    }

    /// Reports whether anything is still serving one exact Instance.
    ///
    /// This is a probe rather than a lifecycle operation: it runs nothing in the guest, changes
    /// nothing, and produces no evidence. A backend that cannot answer says
    /// [`SandboxLiveness::Unknown`] rather than guessing, because a guess here would be reported
    /// to a caller as the state of a sandbox it is deciding whether to use.
    fn liveness(&mut self, instance_id: &InstanceId) -> SandboxLiveness;

    /// Whether a command whose caller died has ended and left its machine fit to serve (ADR 0117).
    ///
    /// Only a proof may answer [`CommandEnd::Ended`]: the engine keeps the machine for it. The
    /// default has none, and the engine then releases the machine.
    fn command_end(&mut self, _instance_id: &InstanceId) -> CommandEnd {
        CommandEnd::Unknown
    }

    /// Inspects one exact Instance through the bounded portable state model.
    ///
    /// # Errors
    ///
    /// Returns a typed backend failure when the Instance cannot be inspected exactly.
    fn inspect(
        &mut self,
        request: InspectionRequest<'_>,
    ) -> Result<InspectionObservation, BackendFailure>;

    /// Releases resources owned for one exact Instance.
    ///
    /// # Errors
    ///
    /// Returns a typed backend failure when cleanup cannot produce terminal evidence.
    fn cleanup(
        &mut self,
        request: CleanupRequest<'_>,
    ) -> Result<CleanupObservation, BackendFailure>;

    /// Reads one exact Instance into a Suspension's staging directory and ends it (ADR 0034).
    ///
    /// The default refuses with nothing done, which is what every backend that cannot capture a
    /// running machine answers; the Instance keeps running. One that can calls
    /// [`SuspendRequest::begin`] before it asks the machine for anything.
    ///
    /// # Errors
    ///
    /// Returns [`BackendFailureKind::MachineBusy`] or [`BackendFailureKind::CapacityExhausted`]
    /// when nothing was done and the machine runs on. Any other kind means that the suspension
    /// started and could not finish; the machine may then be gone and the caller must still clean
    /// it up.
    fn suspend(
        &mut self,
        _request: SuspendRequest<'_>,
    ) -> Result<SuspendObservation, BackendFailure> {
        Ok(SuspendObservation::Refused)
    }
}
