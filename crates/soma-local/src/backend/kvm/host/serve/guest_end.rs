//! A guest that shuts down or restarts from inside (SOMA#258).
//!
//! The guest ends its machine on its own, so nothing asks this host about it: a watcher thread
//! learns of it, either from this process's own sandbox thread or from the jailed worker's exit
//! status, and tells the serve loop over the host's own socket, as the idle watcher does. The
//! loop then answers on the one thread that owns the machine. A restart starts the same Instance
//! again in place, with the same volume and request, so the desktop comes back by itself. A
//! shutdown releases the machine and leaves a marker beside the socket, so reading the Instance
//! says the guest shut it down rather than that its machine was lost.

use std::{
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    thread,
    time::Duration,
};

use soma_kvm::x86_64::GuestEnd;
use soma_vmm::sandbox::guest_end;

use soma::BackendFailureKind;

use crate::backend::kvm::{
    KvmBackend,
    lifecycle::{LaunchExtras, LaunchTuning},
    prepared::PreparedGeneration,
};

use super::super::{
    Launched, channel,
    wire::{Call, LaunchWire},
};

/// How often the watcher looks for the guest's own end.
const POLL: Duration = Duration::from_millis(25);

/// The marker a guest shutdown leaves beside the host's socket.
pub(in crate::backend::kvm) fn shutdown_marker(socket: &Path) -> PathBuf {
    socket.with_extension("guest-shutdown")
}

/// Whether the guest has already ended its machine via power-off, without consuming that state.
pub(super) fn observed_power_off(worker: Option<i32>) -> bool {
    match worker {
        None => guest_end::peek_observed() == Some(GuestEnd::PowerOff),
        Some(pid) => matches!(worker_status(pid), Worker::Ended(Some(GuestEnd::PowerOff))),
    }
}

/// Whether the jailed child `pid` is still running (neither exited nor reaped).
pub(in crate::backend::kvm) fn worker_is_running(pid: i32) -> bool {
    matches!(worker_status(pid), Worker::Running)
}

/// Generates a fresh 32-hex operation identity for a guest-triggered relaunch.
///
/// The host daemon records each launch under its operation identity and refuses a second launch
/// reusing the terminated one (`InstanceError::Terminated`), so an in-place reboot must carry a
/// new operation identity of its own.
fn fresh_operation_id() -> Result<soma::OperationId, BackendFailureKind> {
    use std::fmt::Write as _;

    let bytes = crate::backend::kvm::identity::fresh16();
    let hex = bytes
        .iter()
        .fold(String::with_capacity(32), |mut out, byte| {
            let _ignored = write!(out, "{byte:02x}");
            out
        });
    soma::OperationId::new(hex).map_err(|_| BackendFailureKind::Unavailable)
}

/// Starts the same Instance again after the guest restarted it: a fresh boot of the same
/// Generation with the same volume and shape, never the checkpoint or suspension it may first
/// have come from, which would undo everything since.
pub(super) fn relaunch(
    backend: &mut KvmBackend,
    request: &LaunchWire,
    prepared: &PreparedGeneration,
) -> Result<Launched, BackendFailureKind> {
    let operation = fresh_operation_id()?;
    backend.begin_operation(&operation);
    backend
        .launch_resident(
            &operation,
            &request.instance_id,
            prepared,
            &request.shape,
            LaunchExtras {
                volume: request.volume.clone(),
                windowed: request.windowed,
                checkpoint: None,
                resume: None,
                tuning: LaunchTuning {
                    ephemeral_writeback: request.ephemeral_writeback,
                    huge_pages: request.huge_pages,
                    dedicated_cpu: request.dedicated_cpu,
                },
            },
        )
        .map_err(|failure| failure.kind())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum WatchAction {
    Continue,
    GuestEnded { reboot: bool },
    Shutdown,
    Stop,
}

fn next_action(worker: Option<Worker>, resident_end: Option<GuestEnd>) -> WatchAction {
    match worker {
        None => match resident_end {
            None => WatchAction::Continue,
            Some(GuestEnd::PowerOff) => WatchAction::GuestEnded { reboot: false },
            Some(GuestEnd::Reboot) => WatchAction::GuestEnded { reboot: true },
        },
        Some(Worker::Running) => WatchAction::Continue,
        Some(Worker::Ended(Some(GuestEnd::PowerOff))) => WatchAction::GuestEnded { reboot: false },
        Some(Worker::Ended(Some(GuestEnd::Reboot))) => WatchAction::GuestEnded { reboot: true },
        // The jailed worker exited unexpectedly (crash, OOM, or external kill): tear down the host
        // so its socket never stays bound reporting a dead machine as ready.
        Some(Worker::Ended(None)) => WatchAction::Shutdown,
        Some(Worker::Gone) => WatchAction::Stop,
    }
}

/// Starts the watcher for the machine just launched; `worker` is its jailed worker, if any.
pub(super) fn watch(socket: PathBuf, worker: Option<i32>) {
    let _ignored = thread::Builder::new()
        .name("soma-machine-guest-end".to_owned())
        .spawn(move || {
            loop {
                thread::sleep(POLL);
                let action = match worker {
                    None => next_action(None, guest_end::take_observed()),
                    Some(pid) => next_action(Some(worker_status(pid)), None),
                };
                match action {
                    WatchAction::Continue => {}
                    WatchAction::Stop => return,
                    WatchAction::Shutdown => {
                        if let Ok(mut stream) = UnixStream::connect(&socket) {
                            let _ignored = channel::write_line(&mut stream, &Call::Shutdown);
                        }
                        return;
                    }
                    WatchAction::GuestEnded { reboot } => {
                        if !reboot {
                            // Written before the serve loop releases the machine so an inspect
                            // racing with release reads `guest_shutdown` rather than
                            // `machine_lost` (SOMA#258).
                            let _ignored = std::fs::write(shutdown_marker(&socket), b"");
                        }
                        if let Ok(mut stream) = UnixStream::connect(&socket) {
                            let _ignored =
                                channel::write_line(&mut stream, &Call::GuestEnded { reboot });
                        }
                        return;
                    }
                }
            }
        });
}

#[derive(Clone, Copy)]
enum Worker {
    Running,
    /// The worker exited; with the guest's own end when its status names one.
    Ended(Option<GuestEnd>),
    /// The worker was already reaped by the release that ended it.
    Gone,
}

/// Reads the worker's exit without reaping it, so the release that follows still owns the wait.
fn worker_status(pid: i32) -> Worker {
    use rustix::process::{Pid, WaitId, WaitIdOptions, waitid};

    let Some(pid) = Pid::from_raw(pid) else {
        return Worker::Gone;
    };
    let options = WaitIdOptions::EXITED | WaitIdOptions::NOWAIT | WaitIdOptions::NOHANG;
    match waitid(WaitId::Pid(pid), options) {
        Ok(None) => Worker::Running,
        Ok(Some(status)) => Worker::Ended(
            status
                .exit_status()
                .filter(|_| status.exited())
                .and_then(guest_end::from_status),
        ),
        Err(_) => Worker::Gone,
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::shutdown_marker;

    /// The host writes the marker the runtime reads.
    #[test]
    fn the_host_and_the_runtime_name_one_marker() {
        let directory = Path::new("/run/soma");
        let instance = soma::InstanceId::new("0123456789abcdef0123456789abcdef").expect("id");
        assert_eq!(
            shutdown_marker(&super::super::super::channel::socket_path(
                directory, &instance
            )),
            crate::backend::guest_shutdown_marker(directory, &instance)
        );
    }

    #[test]
    fn the_marker_sits_beside_the_socket() {
        assert_eq!(
            shutdown_marker(Path::new("/run/soma/abc.sock")),
            Path::new("/run/soma/abc.guest-shutdown")
        );
    }

    #[test]
    fn each_relaunch_operation_id_is_fresh_hex() {
        let first = super::fresh_operation_id().expect("first");
        let second = super::fresh_operation_id().expect("second");
        assert_eq!(first.as_str().len(), 32);
        assert_eq!(second.as_str().len(), 32);
        assert_ne!(first, second);
    }

    #[test]
    fn jailed_watcher_keeps_polling_while_running_and_shuts_down_on_unexpected_exit() {
        use super::{GuestEnd, WatchAction, Worker, next_action};

        assert_eq!(
            next_action(Some(Worker::Running), None),
            WatchAction::Continue
        );
        assert_eq!(
            next_action(Some(Worker::Ended(Some(GuestEnd::PowerOff))), None),
            WatchAction::GuestEnded { reboot: false }
        );
        assert_eq!(
            next_action(Some(Worker::Ended(Some(GuestEnd::Reboot))), None),
            WatchAction::GuestEnded { reboot: true }
        );
        assert_eq!(
            next_action(Some(Worker::Ended(None)), None),
            WatchAction::Shutdown
        );
        assert_eq!(next_action(Some(Worker::Gone), None), WatchAction::Stop);
        assert_eq!(next_action(None, None), WatchAction::Continue);
        assert_eq!(
            next_action(None, Some(GuestEnd::PowerOff)),
            WatchAction::GuestEnded { reboot: false }
        );
    }

    #[test]
    fn worker_is_running_observes_child_exit_without_reaping_it() {
        let mut child = std::process::Command::new("sh")
            .args(["-c", "sleep 60"])
            .spawn()
            .expect("spawn child");
        let pid = i32::try_from(child.id()).expect("child pid fits i32");
        assert!(super::worker_is_running(pid));

        child.kill().expect("kill child");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while super::worker_is_running(pid) && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(
            !super::worker_is_running(pid),
            "exited child must report not running before reap"
        );
        // Reap must still succeed because waitid used WNOWAIT.
        let status = child
            .wait()
            .expect("child still waitable after non-reaping poll");
        assert!(!status.success());
    }
}
