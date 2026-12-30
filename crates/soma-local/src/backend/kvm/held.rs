//! Who holds the machine one Instance is running on.
//!
//! There are two answers and the lifecycle above must not care which. Either this process holds
//! the machine on a thread of its own, which is the one-shot shape a `soma run` needs and the
//! only shape that existed before, or a jailed worker holds it and this process addresses it
//! over a pre-connected control socket.
//!
//! The second is the one that closes the gap: a machine in a jail has no socket, no filesystem,
//! no procfs, no capabilities, an ephemeral identity in its own user namespace, and a seccomp
//! filter that kills every syscall a server needs. The first remains because a host that cannot
//! build a jail must be able to say so rather than silently serve one lifecycle as the other.

use soma::{
    BackendFailureKind, CleanupMethod, FileAnswer, FileOperation, InstanceId, PtyAnswer,
    PtyOperation,
};
use soma_guest::GuestCommand;
use soma_vmm::sandbox::{Completed, Session, SuspendTarget, Suspension};

use super::jailed::Jailed;
use super::lifecycle::Force;
use super::start::failure_kind;

mod release;

pub(super) use release::finish_released;
use release::release_resident;

/// The machine one live Instance is running on.
pub(super) enum Held {
    /// This process holds it, on the sandbox thread that owns it for its whole life.
    Resident(Session),
    /// A jailed worker holds it, and this process is its supervisor.
    Jailed(Box<Jailed>),
}

impl Held {
    /// Whether this machine may still be addressed.
    pub(super) const fn is_usable(&self) -> bool {
        match self {
            Self::Resident(session) => session.is_usable(),
            Self::Jailed(jailed) => jailed.is_usable(),
        }
    }

    /// Whether the process holding the machine still runs; a jailed worker ends with its machine.
    pub(super) fn worker_alive(&self) -> bool {
        match self {
            Self::Resident(session) => session.is_usable(),
            Self::Jailed(jailed) => jailed.worker_alive(),
        }
    }

    /// The jailed worker's process, which ends with a status naming a guest's own end.
    pub(super) fn worker_pid(&self) -> Option<i32> {
        match self {
            Self::Resident(_) => None,
            Self::Jailed(jailed) => jailed.pid(),
        }
    }

    /// The cgroup leaf of the jail holding this machine, until that jail is proven gone.
    pub(super) fn jail_leaf(&self) -> Option<String> {
        match self {
            Self::Resident(_) => None,
            Self::Jailed(jailed) => jailed.leaf(),
        }
    }

    /// The host-namespace PID of the process holding guest RAM and vCPU threads.
    pub(super) fn host_pid(&self) -> u32 {
        host_pid_for(self.worker_pid(), std::process::id())
    }

    /// Leaves the volume a fork copied to the machine, whose launch has been answered.
    pub(super) fn keep_clone(&mut self) {
        if let Self::Jailed(jailed) = self {
            jailed.keep_clone();
        }
    }

    /// Runs one bounded command on the machine, wherever it is.
    pub(super) fn execute(
        &mut self,
        command: GuestCommand,
    ) -> Result<Completed, BackendFailureKind> {
        match self {
            Self::Resident(session) => session.execute(command).map_err(failure_kind),
            Self::Jailed(jailed) => jailed.execute(&command),
        }
    }

    /// Runs one bounded command on the machine, reporting each output chunk to `sink` while it
    /// runs, wherever the machine is.
    pub(super) fn execute_streaming(
        &mut self,
        command: GuestCommand,
        sink: soma::OutputSink<'_>,
    ) -> Result<Completed, BackendFailureKind> {
        match self {
            Self::Resident(session) => session
                .execute_streaming(command, |source, bytes| {
                    sink(
                        match source {
                            soma_guest::OutputSource::Stdout => soma::OutputChannel::Stdout,
                            soma_guest::OutputSource::Stderr => soma::OutputChannel::Stderr,
                        },
                        bytes,
                    );
                })
                .map_err(failure_kind),
            Self::Jailed(jailed) => jailed.execute_streaming(&command, sink),
        }
    }

    pub(super) fn change_workspace(
        &mut self,
        change: soma_vmm::sandbox::WorkspaceChange,
    ) -> Result<soma_guest::WorkspaceOutcome, BackendFailureKind> {
        match self {
            Self::Resident(session) => session.change_workspace(change).map_err(failure_kind),
            Self::Jailed(jailed) => jailed.change_workspace(change),
        }
    }

    pub(super) fn change_extra_volume(
        &mut self,
        change: soma_vmm::sandbox::ExtraVolumeChange,
    ) -> Result<soma_guest::ExtraVolumeStatus, BackendFailureKind> {
        match self {
            Self::Resident(session) => session.change_extra_volume(change).map_err(failure_kind),
            Self::Jailed(jailed) => jailed.change_extra_volume(change),
        }
    }

    pub(super) fn pause(&mut self) -> Result<(), BackendFailureKind> {
        match self {
            Self::Resident(session) => session.pause().map_err(failure_kind),
            Self::Jailed(jailed) => jailed.pause(),
        }
    }

    pub(super) fn resume(&mut self) -> Result<(), BackendFailureKind> {
        match self {
            Self::Resident(session) => session.resume().map_err(failure_kind),
            Self::Jailed(jailed) => jailed.resume(),
        }
    }

    pub(super) fn checkpoint(
        &mut self,
        job: soma_vmm::sandbox::CheckpointJob,
    ) -> Result<(soma_kvm::snapshot::Digest, soma::CheckpointGuest), crate::CheckpointFailure> {
        use soma_vmm::sandbox::CheckpointJobError;
        match self {
            Self::Resident(session) => session
                .checkpoint(job, super::checkpoint::CHECKPOINT_CEILING)
                .map(|(manifest, guest)| {
                    let digest = soma_kvm::snapshot::Digest::of(&manifest.encode());
                    (digest, guest)
                })
                .map_err(|error| match error {
                    CheckpointJobError::CaptureRefused => crate::CheckpointFailure::CaptureRefused,
                    CheckpointJobError::ExtraVolumesAttached => {
                        crate::CheckpointFailure::ExtraVolumesAttached
                    }
                    CheckpointJobError::SourceUnconfirmed => crate::CheckpointFailure::Unconfirmed,
                }),
            Self::Jailed(jailed) => jailed.checkpoint(&job),
        }
    }

    /// Performs one filesystem operation on the machine, wherever it is.
    pub(super) fn file(
        &mut self,
        operation: FileOperation,
    ) -> Result<FileAnswer, BackendFailureKind> {
        match self {
            Self::Resident(session) => session.file(operation).map_err(failure_kind),
            Self::Jailed(jailed) => jailed.file(&operation),
        }
    }

    /// Performs one terminal operation on the machine, wherever it is.
    pub(super) fn pty(&mut self, operation: PtyOperation) -> Result<PtyAnswer, BackendFailureKind> {
        match self {
            Self::Resident(session) => session.pty(operation).map_err(failure_kind),
            Self::Jailed(jailed) => jailed.pty(operation),
        }
    }

    /// Reads the machine into `staging` and releases it (ADR 0034); `false` is a refusal with
    /// nothing done, and so is `CapacityExhausted`, for want of room on the disk. A jailed worker's control protocol does not carry a suspension yet, so it
    /// refuses, exactly as it refuses a filesystem request.
    pub(super) fn suspend(
        &mut self,
        staging: &std::path::Path,
    ) -> Result<bool, BackendFailureKind> {
        match self {
            Self::Resident(session) => {
                let target = SuspendTarget {
                    available_bytes: free_at(staging),
                    directory: staging.to_path_buf(),
                };
                match session.suspend(target) {
                    Ok(Suspension::Captured(captured)) => {
                        // Written before the answer, which carries nothing else, so that the
                        // caller finds it beside the members.
                        let lost = captured.lost_writes;
                        if let Err(error) = crate::suspension::note_lost_writes(staging, lost) {
                            eprintln!("soma: {lost} lost writes were not noted: {error}");
                        }
                        Ok(true)
                    }
                    Ok(Suspension::Refused | Suspension::ExtraVolumesAttached) => Ok(false),
                    Ok(Suspension::NoRoom) => Err(BackendFailureKind::CapacityExhausted),
                    Err(error) => Err(failure_kind(error)),
                }
            }
            Self::Jailed(_) => Ok(false),
        }
    }

    /// Releases everything the machine owns and reports how it ended.
    ///
    /// A forced release ends the machine immediately. One that asks the guest first reports
    /// whether it acknowledged the shutdown.
    ///
    /// # Errors
    ///
    /// Gives the machine back when its jail could not be proven gone. It answers no request
    /// from then on, and releasing it again tries the teardown again.
    pub(super) fn release(
        self,
        instance: &InstanceId,
        force: Force,
        anchors: Option<&super::jailed::Anchors>,
    ) -> Result<CleanupMethod, Self> {
        match self {
            Self::Resident(session) => Ok(release_resident(session, instance, force)),
            Self::Jailed(mut jailed) => match jailed.release(force, anchors) {
                Ok(method) => Ok(method),
                Err(_) => Err(Self::Jailed(jailed)),
            },
        }
    }
}

/// The room for a Suspension staged at `staging`; none where the filesystem does not say.
fn free_at(staging: &std::path::Path) -> u64 {
    soma_storage::space::of(staging).map_or_else(
        |error| {
            eprintln!("soma: the free room for a suspension could not be read: {error}");
            0
        },
        |space| space.available_bytes,
    )
}

/// Resolves the host PID to report for autosize and operator accounting.
pub(super) fn host_pid_for(worker_pid: Option<i32>, fallback_pid: u32) -> u32 {
    worker_pid
        .and_then(|pid| u32::try_from(pid).ok())
        .filter(|&pid| pid != 0)
        .unwrap_or(fallback_pid)
}
