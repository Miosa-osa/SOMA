//! Ending a host whose name was taken from it.
//!
//! A host is reached by its socket's name and by nothing else. This build removes and replaces
//! a name only under the directory's lock and only when nothing listens on it, so it never takes
//! the name of a living host. A process built before the lock does: it unlinks a name it could
//! not connect to, and unlinks its own Instance's name by path when it leaves, whoever holds it
//! by then. Machine hosts of such a build keep running across an upgrade.
//!
//! A host that lost its name cannot get it back, since a bound socket cannot be named again, and
//! the next host of its Instance binds the same name beside it. So it does not stay: its
//! listener is shut down, the serve loop's accept fails, and the loop releases the machine on
//! its way out, as it does for any listener that failed. The release leaves the name and the
//! jail record alone unless they are still this host's.
//!
//! The loop reads its listener only between requests, and a command may run for an hour. So the
//! machine's jailed worker is killed as well ([`Worker`]): the exchange the loop is waiting in
//! fails at once, and the machine stops running then rather than when the command would have
//! ended. The command is lost, and its caller is told that the machine is unavailable. A machine
//! that is not in a jail has no process of its own to kill, and stays until the request being
//! served ends, which for a command is at most five minutes
//! ([`COMMAND_CEILING`](crate::backend::kvm::lifecycle::COMMAND_CEILING)).
//!
//! The loop may instead be waiting for a caller that has stopped reading its answer, which
//! killing the worker does not end. That wait ends by itself: a caller that has not taken a whole
//! line two and a half minutes after it was begun is given up, however much of it it took. The
//! machine is released only after that, and for one that is not in a jail the wait is added to
//! the time its request may take. The lines of one streamed command's output share one such
//! limit, and the line that ends the stream has its own.

use std::{
    net::Shutdown,
    os::{
        fd::{AsFd as _, OwnedFd},
        unix::net::{UnixListener, UnixStream},
    },
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicI32, Ordering},
    },
    thread,
    time::Duration,
};

use super::super::channel;

/// How often a host looks at its own name.
const TICK: Duration = Duration::from_secs(15);

/// The jailed worker holding this host's machine now, as the serve loop last set it.
///
/// Nought is no worker: the machine is not in a jail, or there is none yet.
#[derive(Default)]
pub(super) struct Worker(AtomicI32);

impl Worker {
    /// Records the worker of the machine just launched, in place of any before it.
    pub(super) fn now(&self, pid: Option<i32>) {
        self.0.store(pid.unwrap_or(0), Ordering::Release);
    }

    pub(super) fn pid(&self) -> Option<i32> {
        Some(self.0.load(Ordering::Acquire)).filter(|pid| *pid > 0)
    }

    /// Whether there was a worker and it no longer runs.
    ///
    /// The loop asks this before it ends on a message that says so: the watcher of a host whose
    /// name was taken reaches the host that took it, whose own worker still runs.
    pub(super) fn ended(&self) -> bool {
        self.pid()
            .is_some_and(|pid| !super::guest_end::worker_is_running(pid))
    }

    /// Kills the worker, if it still runs, without reaping it: the release does that.
    ///
    /// The release may reap it at any moment, after which its number can be another process's.
    /// So the process is pinned first, and is signalled only when what was pinned is a running
    /// child of this process, which a stranger given the number is not.
    fn kill(&self) {
        use rustix::process::{
            Pid, PidfdFlags, Signal, WaitId, WaitIdOptions, pidfd_open, pidfd_send_signal, waitid,
        };

        let Some(pid) = self.pid().and_then(Pid::from_raw) else {
            return;
        };
        let Ok(pinned) = pidfd_open(pid, PidfdFlags::empty()) else {
            return;
        };
        let look = WaitIdOptions::EXITED | WaitIdOptions::NOWAIT | WaitIdOptions::NOHANG;
        if matches!(waitid(WaitId::PidFd(pinned.as_fd()), look), Ok(None)) {
            let _ignored = pidfd_send_signal(&pinned, Signal::KILL);
        }
    }
}

/// Watches `socket`, the name `listener` is a second handle to the socket of, for the host whose
/// machine `worker` holds.
pub(super) fn watch(socket: PathBuf, listener: Option<UnixListener>, worker: Arc<Worker>) {
    watch_every(socket, listener, worker, TICK);
}

fn watch_every(
    socket: PathBuf,
    listener: Option<UnixListener>,
    worker: Arc<Worker>,
    tick: Duration,
) {
    let Some(listener) = listener else {
        return;
    };
    let _unwatched = thread::Builder::new()
        .name("soma-machine-name".to_owned())
        .spawn(move || {
            let mut listener = Some(listener);
            loop {
                thread::sleep(tick);
                match channel::alone_in_directory(&socket, || channel::standing(&socket)) {
                    // Still named, or the directory could not be asked just now.
                    Ok(Some(true)) | Err(()) => {}
                    // The host gave the name up itself, on its way out.
                    Ok(None) => return,
                    Ok(Some(false)) => {
                        if let Some(listener) = listener.take() {
                            eprintln!("soma: this host's socket name was taken from it; ending");
                            // The standard library offers `shutdown` only on a stream; it is the
                            // same call on any socket.
                            let _ignored =
                                UnixStream::from(OwnedFd::from(listener)).shutdown(Shutdown::Both);
                        }
                        // On every tick until the host is gone: a restart the guest had already
                        // asked for may put another worker in the place of the one killed.
                        worker.kill();
                    }
                }
            }
        });
}

#[cfg(test)]
mod tests {
    use std::{os::unix::process::ExitStatusExt as _, process::Command, sync::mpsc};

    use super::*;

    /// What a process built before the directory lock does to a name: unlink it by path, and
    /// let the next host bind it. The host that held it must not go on holding a machine nobody
    /// can reach, and must not take the newcomer's name with it when it leaves.
    #[test]
    fn a_host_whose_name_was_taken_stops_serving_and_leaves_the_name_alone() {
        let directory = tempfile::tempdir().expect("directory");
        let socket = directory
            .path()
            .join("0123456789abcdef0123456789abcdef.sock");
        let listener = channel::bind(&socket).expect("the host binds its name");
        let tick = Duration::from_millis(10);
        let worker = Arc::new(Worker::default());
        let handle = listener.try_clone().ok();
        watch_every(socket.clone(), handle, Arc::clone(&worker), tick);
        thread::sleep(tick * 5);
        let _caller = UnixStream::connect(&socket).expect("a host that holds its name is reached");
        assert!(listener.accept().is_ok(), "and keeps serving");

        std::fs::remove_file(&socket).expect("the name is unlinked by path");
        let newcomer = UnixListener::bind(&socket).expect("the next host binds the name");

        // The serve loop's accept, which is what ends the loop and releases the machine.
        let (ended, end) = mpsc::channel();
        let accepting = listener.try_clone().expect("the loop's listener");
        thread::spawn(move || ended.send(accepting.accept().is_err()));
        assert_eq!(
            end.recv_timeout(Duration::from_secs(10)),
            Ok(true),
            "the displaced host's accept must fail"
        );
        channel::unbind(&socket, &listener);
        assert!(
            UnixStream::connect(&socket).is_ok(),
            "the newcomer keeps the name the displaced host gave up"
        );
        drop(newcomer);
    }

    /// The loop is waiting for the machine to answer a command when the name goes, so it does
    /// not look at its listener. The machine must end all the same, and so must the one a restart
    /// put in its place.
    #[test]
    fn a_displaced_host_ends_a_machine_that_is_running_a_command() {
        let directory = tempfile::tempdir().expect("directory");
        let socket = directory
            .path()
            .join("0123456789abcdef0123456789abcdef.sock");
        let listener = channel::bind(&socket).expect("the host binds its name");
        let worker = Arc::new(Worker::default());
        let running = || {
            let child = Command::new("sleep").arg("60").spawn().expect("a worker");
            worker.now(i32::try_from(child.id()).ok());
            child
        };
        let mut first = running();
        let tick = Duration::from_millis(10);
        let handle = listener.try_clone().ok();
        watch_every(socket.clone(), handle, Arc::clone(&worker), tick);
        thread::sleep(tick * 5);
        assert!(
            matches!(first.try_wait(), Ok(None)),
            "a host that holds its name keeps its machine"
        );

        std::fs::remove_file(&socket).expect("the name is unlinked by path");
        let ended = first.wait().expect("the worker");
        assert_eq!(ended.signal(), Some(libc::SIGKILL));
        let ended = running().wait().expect("the worker a restart started");
        assert_eq!(ended.signal(), Some(libc::SIGKILL));
        channel::unbind(&socket, &listener);
    }
}
