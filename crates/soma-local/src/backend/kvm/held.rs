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

use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::Duration;

use soma::{
    BackendFailureKind, CleanupMethod, FileAnswer, FileOperation, InstanceId, PtyAnswer,
    PtyOperation,
};
use soma_guest::GuestCommand;
use soma_kvm::x86_64::SandboxEvidence;
use soma_vmm::sandbox::{Completed, Session, SuspendTarget, Suspension, Teardown, dump_timeline};

use super::jailed::Jailed;
use super::start::failure_kind;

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

    /// Whether the underlying VM worker process is still running.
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

    /// The host-namespace PID of the process holding guest RAM and vCPU threads.
    pub(super) fn host_pid(&self) -> u32 {
        host_pid_for(self.worker_pid(), std::process::id())
    }

    /// Runs one bounded command on the machine, wherever it is.
    pub(super) fn execute(
        &mut self,
        command: GuestCommand,
        deadline: Duration,
    ) -> Result<Completed, BackendFailureKind> {
        match self {
            Self::Resident(session) => session.execute(command, deadline).map_err(failure_kind),
            Self::Jailed(jailed) => jailed.execute(&command),
        }
    }

    /// Runs one bounded command on the machine, reporting each output chunk to `sink` while it
    /// runs, wherever the machine is.
    pub(super) fn execute_streaming(
        &mut self,
        command: GuestCommand,
        deadline: Duration,
        sink: soma::OutputSink<'_>,
    ) -> Result<Completed, BackendFailureKind> {
        match self {
            Self::Resident(session) => session
                .execute_streaming(command, deadline, |source, bytes| {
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
    ) -> Result<soma_kvm::snapshot::Digest, crate::CheckpointFailure> {
        use soma_vmm::sandbox::CheckpointJobError;
        match self {
            Self::Resident(session) => session
                .checkpoint(job, super::checkpoint::CHECKPOINT_CEILING)
                .map(|manifest| soma_kvm::snapshot::Digest::of(&manifest.encode()))
                .map_err(|error| match error {
                    CheckpointJobError::CaptureRefused => crate::CheckpointFailure::CaptureRefused,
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
    /// nothing done. A jailed worker's control protocol does not carry a suspension yet, so it
    /// refuses, exactly as it refuses a filesystem request.
    pub(super) fn suspend(
        &mut self,
        staging: std::path::PathBuf,
    ) -> Result<bool, BackendFailureKind> {
        match self {
            Self::Resident(session) => {
                match session.suspend(SuspendTarget { directory: staging }) {
                    Ok(Suspension::Captured(_)) => Ok(true),
                    Ok(Suspension::Refused) => Ok(false),
                    Err(error) => Err(failure_kind(error)),
                }
            }
            Self::Jailed(_) => Ok(false),
        }
    }

    /// Releases everything the machine owns and reports how it ended.
    ///
    /// A forced release ends the machine immediately. A graceful release reports whether the
    /// guest acknowledged shutdown.
    pub(super) fn release(
        self,
        instance: &InstanceId,
        forced: bool,
    ) -> Result<CleanupMethod, BackendFailureKind> {
        match self {
            Self::Resident(session) => Ok(release_resident(session, instance, forced)),
            Self::Jailed(jailed) => jailed.release(forced),
        }
    }
}

/// The switch that makes a forced release end the machine without asking the guest.
///
/// Off by default. Without it, dropping the session closes its request channel and the sandbox
/// thread treats that as an ordinary end: it asks the guest to shut down and waits for the guest
/// kernel's whole poweroff path, so a "forced" destroy costs a graceful one.
const IMMEDIATE_FORCED_RELEASE: &str = "SOMA_IMMEDIATE_FORCED_DESTROY";

/// Whether a forced release aborts the machine rather than shutting the guest down.
///
/// Read once per process. A machine host inherits the environment of the service that spawned
/// it, so the service's setting is the one every machine it holds follows.
pub(super) fn immediate_forced_release() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| enabled(std::env::var(IMMEDIATE_FORCED_RELEASE).ok().as_deref()))
}

/// Only an explicit `1` or `true` turns a switch on; anything else leaves the default.
pub(super) fn enabled(value: Option<&str>) -> bool {
    matches!(value, Some("1" | "true"))
}

/// Releases of aborted machines that are still under way in this process.
fn pending() -> std::sync::MutexGuard<'static, Vec<Teardown>> {
    static PENDING: Mutex<Vec<Teardown>> = Mutex::new(Vec::new());
    PENDING.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Waits until every aborted machine this process held is fully released.
///
/// A machine host calls it after it has answered the destroy and closed the caller's
/// connection, so the caller is not held for the release, and before it exits, so the process
/// never outlives a machine it reported released by more than that release takes.
pub(super) fn finish_released() {
    let teardowns = std::mem::take(&mut *pending());
    for teardown in teardowns {
        teardown.wait();
    }
}

/// Releases a machine this process holds.
///
/// A forced release ends the sandbox thread, and the thread finishes the machine before it
/// returns, so it needs nothing else. With [`IMMEDIATE_FORCED_RELEASE`] on, the thread is told
/// to abort, which kicks the vCPU out of `KVM_RUN` without asking the guest and returns as soon
/// as the guest cannot run, leaving the VM's release to [`finish_released`]; otherwise dropping
/// the session asks the guest to shut down first.
fn release_resident(session: Session, instance: &InstanceId, forced: bool) -> CleanupMethod {
    if forced {
        if immediate_forced_release() {
            // Once abort answers, the guest cannot run again. An error means the thread already
            // ended and finished the machine on its way out, so there is nothing left to wait on.
            if let Ok(teardown) = session.abort() {
                pending().push(teardown);
            }
        } else {
            drop(session);
        }
        return CleanupMethod::Forced;
    }
    match session.shutdown() {
        Ok(evidence) => {
            dump_timeline(instance.as_str(), &evidence);
            shutdown_method(&evidence)
        }
        // The exchange did not complete, and the sandbox thread finished the machine on its way
        // out, so the machine is gone and the guest was not the one that ended it.
        Err(_) => CleanupMethod::GracefulThenForced,
    }
}

/// How a guest that was asked to shut down actually left.
///
/// A guest that halted, shut down, reset, or reached its sentinel left on its own, which is a
/// graceful release. Anything else means the host had to end a machine the guest was still in,
/// and reporting that as graceful would describe a termination that did not happen.
fn shutdown_method(evidence: &SandboxEvidence) -> CleanupMethod {
    match evidence.exit {
        Ok(exit) if exit.ended_by_the_guest() => CleanupMethod::Graceful,
        Ok(_) | Err(_) => CleanupMethod::GracefulThenForced,
    }
}

/// Resolves the host PID to report for autosize and operator accounting.
pub(super) fn host_pid_for(worker_pid: Option<i32>, fallback_pid: u32) -> u32 {
    worker_pid
        .and_then(|pid| u32::try_from(pid).ok())
        .filter(|&pid| pid != 0)
        .unwrap_or(fallback_pid)
}

#[cfg(test)]
mod tests {
    use super::enabled;

    #[test]
    fn the_immediate_release_switch_is_off_unless_explicitly_on() {
        assert!(!enabled(None));
        for off in ["", "0", "false", "yes", "TRUE", " 1"] {
            assert!(!enabled(Some(off)), "{off:?} must leave the default");
        }
        assert!(enabled(Some("1")));
        assert!(enabled(Some("true")));
    }
}
