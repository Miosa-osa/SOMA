//! A guest that shuts down or restarts from inside (SOMA#258).
//!
//! The guest ends its machine on its own, so nothing asks this host about it: a watcher thread
//! learns of it, either from this process's own sandbox thread or from the jailed worker's exit
//! status, and tells the serve loop over the host's own socket, as the idle watcher does. What it
//! says is only that the loop should look: how the machine ended is read by the loop from this
//! host's own machine ([`ended`]), because a line on a socket can come from another host. The
//! watcher says it until the end is dealt with, so a line that was lost costs a moment.
//!
//! The loop then answers on the one thread that owns the machine. A restart starts the same Instance
//! again in place, with the workspace it has now, so the desktop comes back by itself. When that
//! workspace cannot be confirmed, or the machine was given a saved disk, the host ends instead
//! and the machine reads as lost; [`restart`](super::restart) holds the rules. A shutdown releases
//! the machine and leaves a marker beside the socket, so reading the Instance says the guest shut
//! it down rather than that its machine was lost.

use std::{
    io::{ErrorKind, Read as _},
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    sync::Arc,
    thread,
    time::Duration,
};

use soma_kvm::x86_64::GuestEnd;
use soma_vmm::sandbox::guest_end;

use super::{
    super::{channel, wire::Call},
    named,
};

/// How often the watcher looks for the guest's own end.
const POLL: Duration = Duration::from_millis(25);
/// How long the watcher waits before it says again that the machine ended.
const AGAIN: Duration = Duration::from_secs(1);

/// The marker a guest shutdown leaves beside the host's socket.
pub(in crate::backend::kvm) fn shutdown_marker(socket: &Path) -> PathBuf {
    socket.with_extension("guest-shutdown")
}

/// How a machine ended that nobody here released.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum End {
    /// Its guest ended it from inside.
    Guest(GuestEnd),
    /// Its jailed worker died otherwise: a crash, an out-of-memory kill, a kill from outside.
    Worker,
}

/// How this host's own machine ended, if it did, without consuming that state.
///
/// `worker` is the jailed worker holding the machine; without one this process holds it. A worker
/// that was already reaped has been released, so it names no end.
pub(super) fn ended(worker: Option<i32>) -> Option<End> {
    match worker.map(worker_status) {
        None => guest_end::peek_observed().map(End::Guest),
        Some(Worker::Ended(end)) => Some(end.map_or(End::Worker, End::Guest)),
        Some(Worker::Running | Worker::Gone) => None,
    }
}

/// The same, for the serve loop, which releases the machine next: a power-off leaves its marker
/// beside `socket` before that.
pub(super) fn noted(worker: Option<i32>, socket: &Path) -> Option<End> {
    let end = ended(worker);
    if end == Some(End::Guest(GuestEnd::PowerOff)) {
        let _ignored = std::fs::write(shutdown_marker(socket), b"");
    }
    end
}

/// Whether the jailed child `pid` is still running (neither exited nor reaped).
pub(in crate::backend::kvm) fn worker_is_running(pid: i32) -> bool {
    matches!(worker_status(pid), Worker::Running)
}

/// Starts the one watcher of this host, for whichever machine `worker` names at the time.
///
/// It ends when the host's name is gone or nobody listens behind it, because then the host is
/// leaving. Any other failure to connect, such as a process out of descriptors, passes.
pub(super) fn watch(socket: PathBuf, worker: Arc<named::Worker>) {
    let _ignored = thread::Builder::new()
        .name("soma-machine-guest-end".to_owned())
        .spawn(move || {
            loop {
                thread::sleep(POLL);
                if ended(worker.pid()).is_none() {
                    continue;
                }
                match UnixStream::connect(&socket) {
                    Ok(mut stream) => {
                        let _ignored = channel::write_line(&mut stream, &Call::WorkerEnded);
                        // The loop answers nothing and closes the connection once it is done.
                        let _closed = stream.read(&mut [0]);
                    }
                    Err(error)
                        if matches!(
                            error.kind(),
                            ErrorKind::NotFound | ErrorKind::ConnectionRefused
                        ) =>
                    {
                        return;
                    }
                    Err(_) => {}
                }
                thread::sleep(AGAIN);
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
    use std::{
        os::unix::net::UnixListener,
        process::{Child, Command, Stdio},
        time::Instant,
    };

    use soma_vmm::sandbox::guest_end::{GUEST_POWER_OFF_STATUS, GUEST_REBOOT_STATUS};

    use super::*;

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

    /// A worker of this process that ended with `status`, and its number.
    fn exited(status: i32) -> (Child, i32) {
        let mut child = Command::new("sh")
            .args(["-c", &format!("read _; exit {status}")])
            .stdin(Stdio::piped())
            .spawn()
            .expect("a worker");
        let pid = i32::try_from(child.id()).expect("a pid");
        assert_eq!(ended(Some(pid)), None, "a running worker has not ended");
        drop(child.stdin.take());
        while worker_is_running(pid) {
            thread::sleep(Duration::from_millis(5));
        }
        (child, pid)
    }

    #[test]
    fn a_worker_names_its_end_until_it_is_reaped() {
        for (status, end) in [
            (GUEST_POWER_OFF_STATUS, End::Guest(GuestEnd::PowerOff)),
            (GUEST_REBOOT_STATUS, End::Guest(GuestEnd::Reboot)),
            (1, End::Worker),
        ] {
            let (mut child, pid) = exited(status);
            assert_eq!(ended(Some(pid)), Some(end));
            child.wait().expect("reaped");
            assert_eq!(ended(Some(pid)), None);
        }
    }

    /// The first connects fail as they do when descriptors run out, and the line of the next one
    /// is lost.
    #[test]
    fn the_watcher_says_that_the_machine_ended_until_it_is_heard() {
        let directory = tempfile::tempdir().expect("directory");
        let socket = directory.path().join("host.sock");
        std::os::unix::fs::symlink(&socket, &socket).expect("a name that cannot be resolved");
        let (mut child, pid) = exited(GUEST_REBOOT_STATUS);
        let worker = Arc::new(named::Worker::default());
        worker.now(Some(pid));

        watch(socket.clone(), worker);
        thread::sleep(POLL * 8);
        let bound = directory.path().join("bound.sock");
        let listener = UnixListener::bind(&bound).expect("a listener");
        listener.set_nonblocking(true).expect("nonblocking");
        std::fs::rename(&bound, &socket).expect("the name resolves again");

        let end = Instant::now() + Duration::from_secs(20);
        let connected = || loop {
            match listener.accept() {
                Ok((stream, _)) => return stream,
                Err(_) => thread::sleep(POLL),
            }
            assert!(Instant::now() < end, "the watcher gave up");
        };
        drop(connected());
        let stream = connected();
        stream.set_nonblocking(false).expect("blocking");
        let call = channel::hear(&stream, Duration::from_secs(10), 1024);
        assert!(matches!(call, Some(Call::WorkerEnded)));
        child.wait().expect("reaped");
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
