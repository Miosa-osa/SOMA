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

use std::{
    net::Shutdown,
    os::{
        fd::OwnedFd,
        unix::net::{UnixListener, UnixStream},
    },
    path::PathBuf,
    thread,
    time::Duration,
};

use super::super::channel;

/// How often a host looks at its own name.
const TICK: Duration = Duration::from_secs(15);

/// Watches `socket`, the name `listener` is a second handle to the socket of.
pub(super) fn watch(socket: PathBuf, listener: Option<UnixListener>) {
    watch_every(socket, listener, TICK);
}

pub(super) fn watch_every(socket: PathBuf, listener: Option<UnixListener>, tick: Duration) {
    let Some(listener) = listener else {
        return;
    };
    let _unwatched = thread::Builder::new()
        .name("soma-machine-name".to_owned())
        .spawn(move || {
            loop {
                thread::sleep(tick);
                match channel::alone_in_directory(&socket, || channel::standing(&socket)) {
                    // Still named, or the directory could not be asked just now.
                    Ok(Some(true)) | Err(()) => {}
                    // The host gave the name up itself, on its way out.
                    Ok(None) => return,
                    Ok(Some(false)) => {
                        eprintln!("soma: this host's socket name was taken from it; ending");
                        // The standard library offers `shutdown` only on a stream; it is the
                        // same call on any socket.
                        let _ignored =
                            UnixStream::from(OwnedFd::from(listener)).shutdown(Shutdown::Both);
                        return;
                    }
                }
            }
        });
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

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
        watch_every(socket.clone(), listener.try_clone().ok(), tick);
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
}
