//! What crosses the thread boundary: the requests, the answers, and the failure type.
//!
//! These are the only two directions the lifecycle and the sandbox thread share, so they are
//! written down once here rather than beside either side. The failure type names the stage
//! rather than carrying the underlying message, because it crosses a thread boundary into a
//! failure a caller may render.

use std::sync::Arc;
use std::time::Duration;

use soma_guest::{ActivationReceipt, GuestCommand, TerminalStatus};
use soma_kvm::head_reads::HeadSpan;
use soma_kvm::x86_64::SandboxEvidence;

use super::super::memory::{MemoryError, MemoryLevel};
use super::super::sterile::Assignment;
use super::Untaken;

use crate::sandbox::{CheckpointJob, CheckpointJobError};
use soma_kvm::snapshot::manifest::CheckpointManifest;

/// What the lifecycle asks a live sandbox to do.
pub enum Request {
    /// Transfer fresh Instance authority into a parked sterile machine, exactly once.
    ///
    /// The assignment is boxed because it is far larger than the other requests and only one
    /// sandbox in its whole life ever receives it.
    Assign(Box<Assignment>),
    /// Raise the machine's link gate, now that the broker has activated the assignment.
    RaiseLink,
    /// Run one bounded command over the authenticated session.
    Execute(GuestCommand),
    /// Run one bounded command and report its output as it arrives.
    ///
    /// It is announced by [`Response::Output`] on the same channel as the final
    /// [`Response::Executed`], so a reply can never be attributed to the wrong command.
    ExecuteStreaming(GuestCommand),
    /// Perform one bounded filesystem operation over the authenticated session.
    File(soma::FileOperation),
    /// Perform one bounded terminal operation over the authenticated session.
    Pty(soma::PtyOperation),
    /// State how much memory should be plugged on top of the boot memory.
    SetRequestedMemory(u64),
    /// Read how much memory is requested and plugged.
    GetMemory,
    /// Stop guest execution and keep the machine resident.
    Pause,
    /// Resume guest execution using the resident resources.
    Resume,
    /// Capture a running Instance to the broker-owned staging descriptors.
    Checkpoint(Box<CheckpointJob>),
    /// Change the backing of the one declared workspace.
    Workspace(super::super::WorkspaceChange),
    /// Change the backing of one declared extra data-volume slot (`0..4`).
    ExtraVolume(super::super::ExtraVolumeChange),
    /// Finish the machine and report its evidence, asking the guest to shut down. A paused
    /// one is resumed for it, because only a running guest can write what it holds. It has this
    /// long to do that.
    Shutdown(Duration),
    /// Ask the guest to retire its session and park, read the machine into the target's staging
    /// directory, and release it (ADR 0034). Refused with nothing sent below guest API level 4.
    Suspend(Box<SuspendTarget>),
    /// End the machine without asking the guest, then report its evidence.
    ///
    /// The vCPU is kicked out of `KVM_RUN` and never re-entered, so nothing the guest does after
    /// this request is received can run. It is what a forced destroy promises, and it costs no
    /// guest poweroff: a guest asked to shut down runs its whole kernel shutdown path first.
    Abort,
}

/// What a live sandbox reports back.
pub enum Response {
    /// The machine is restored, holds no Instance authority, and is parked to be claimed.
    Prepared,
    /// The repaired session minted the capability the broker's activation requires.
    ///
    /// The receipt can only be minted from inside the session, and activation can only be
    /// requested by the peer that claimed the assignment, which is the owner of this Session.
    /// So the two halves meet here: the sandbox thread mints and waits, the owner activates,
    /// and only then is the link raised.
    Minted(Box<ActivationReceipt>),
    /// The sandbox reached an authenticated Ready.
    ///
    /// Carries the head ranges the guest read on the way there. They are what the next head for
    /// the same Generation is warmed with, so that the fault this launch paid is not paid again by
    /// the next one.
    Ready {
        /// Offsets and lengths, never guest bytes.
        head_reads: Vec<HeadSpan>,
    },
    /// Authenticated output of a streaming command waits to be taken. It is not sent again for
    /// what arrives before the owner took it.
    Output(Arc<Untaken>),
    /// One command completed with its typed terminal status.
    Executed(Box<Completed>),
    /// One command was refused with nothing sent: it carries an argument longer than this
    /// guest's agent decodes. The session is untouched.
    ExecuteRefused,
    /// One filesystem operation was performed and the guest answered it.
    FileAnswered(Box<soma::FileAnswer>),
    /// One terminal operation was performed and the guest answered it.
    PtyAnswered(Box<soma::PtyAnswer>),
    /// What the memory device holds, or why it refused.
    Memory(Result<MemoryLevel, MemoryError>),
    /// All guest execution has stopped and the machine remains resident.
    Paused,
    /// The machine was slow to stop, so the pause was taken back and the guest runs on.
    StillRunning,
    /// The resident machine resumed.
    Resumed,
    /// Outcome of the live workspace handoff.
    Workspace(soma_guest::WorkspaceOutcome),
    /// Outcome of one live extra data-volume handoff.
    ExtraVolume(soma_guest::ExtraVolumeStatus),
    /// Result of writing and verifying one unpublished checkpoint, and what its guest did.
    Checkpointed(Result<Box<(CheckpointManifest, soma::CheckpointGuest)>, CheckpointJobError>),
    /// The request was refused because the guest is paused.
    GuestPaused,
    /// The machine stopped and released everything it owned.
    Finished(Box<SandboxEvidence>),
    /// An aborted machine's vCPU will never run again; its release is still under way.
    Halted,
    /// The machine was read into its Suspension members and released.
    Suspended(Box<soma_kvm::x86_64::CaptureOutcome>),
    /// Suspend was refused with nothing sent to suspend the guest: its agent is below API level 5,
    /// or a capture of the machine could only fail. The session is still usable. A paused machine
    /// answers `GuestPaused` instead.
    SuspendRefused,
    /// Suspend was refused the same way, because its members may not fit on the disk.
    SuspendNoRoom,
    /// Suspend was refused because one or more extra data volumes are still attached.
    SuspendExtraVolumesAttached,
    /// The session failed and the thread is ending.
    Failed(SessionError),
}

/// One completed command, as the portable lifecycle reports it.
pub struct Completed {
    pub status: TerminalStatus,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

/// The broker half of an activation, run off the launch path.
pub type ActivationJob = Box<dyn FnOnce() -> Result<(), SessionError> + Send>;

/// How the owner of a session spends the capability the repaired session minted.
pub enum Activation {
    /// The broker accepted the receipt before this returned.
    Done,
    /// The broker still has to be asked. The session asks it on its own thread, raises the
    /// link only after it answers, and reports the launch only once the machine is Ready.
    Deferred(ActivationJob),
}

/// Why a session could not do what was asked.
///
/// The variants name the stage rather than carrying the underlying message, because these cross
/// a thread boundary into a failure a caller may render.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SessionError {
    /// The machine could not be created from the prepared artifacts.
    Create,
    /// The resident checkpoint requires a different host profile.
    CheckpointIncompatible,
    /// The launch page could not be delivered, or the guest never consumed it.
    LaunchPage,
    /// The assigned network could not be activated, so no traffic may flow.
    Network,
    /// The guest did not reach the authenticated session before the boot deadline.
    Boot,
    /// Repair or the readiness probe failed.
    Ready,
    /// A secret this Instance was launched with could not be placed inside it.
    Secret,
    /// A command could not be run over the session.
    Execute,
    /// A command was refused with nothing sent, because it carries an argument longer than this
    /// guest's agent decodes; its Generation must be captured again with a newer agent.
    ///
    /// This refusal does not end the session: nothing reached the guest,
    /// so nothing about the session is uncertain.
    GuestAgentOutdated,
    /// The guest's agent refused a command before it started a process, as for an account the
    /// guest does not have.
    ///
    /// The agent answered and serves on, so this does not end the session either.
    CommandRefused,
    /// The worker could not confirm a complete pause and ended the session.
    Pause,
    /// A vCPU, or a disk request of the host, was slow to stop, so the guest was not paused and
    /// runs on.
    ///
    /// This does not end the session: the pause was taken back whole and may be asked for again.
    PauseNotTaken,
    /// The worker could not confirm resume and ended the session.
    Resume,
    /// The operation requires a running guest. The paused machine remains resident.
    GuestPaused,
    /// A filesystem operation could not be performed over the session.
    File,
    /// A terminal operation could not be performed over the session.
    Pty,
    /// The guest workspace transition or its rollback could not be confirmed.
    Workspace,
    /// An extra data-volume transition or its rollback could not be confirmed.
    ExtraVolume,
    /// The sandbox thread ended without answering.
    Gone,
    /// An earlier operation ended without a certain answer, so this session was ended.
    Poisoned,
    /// The suspended machine could not be quiesced or read; the machine is released.
    Suspend,
}

/// Where a suspension's plaintext members are staged for the store to seal.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SuspendTarget {
    /// A directory on the host's encrypted data mount, created by the read.
    pub directory: std::path::PathBuf,
    /// What is free on the filesystem of that directory. A machine that may need more is refused.
    pub available_bytes: u64,
}
