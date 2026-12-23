//! Ending a host whose machine nobody addresses any more.
//!
//! The end is asked for over the host's own socket rather than by reaching into the machine from
//! another thread, so the release still happens on the one thread that owns it. The request waits
//! behind whatever that thread is serving, so the thread decides again when it reads it.

use std::{
    io::ErrorKind,
    net::Shutdown,
    os::{
        fd::OwnedFd,
        unix::net::{UnixListener, UnixStream},
    },
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use super::super::{channel, wire::Call};

/// How long a host whose machine nobody is addressing stays alive.
///
/// A client that died between launch and destroy would otherwise leave a machine running for as
/// long as this host does, which is forever. The ceiling is generous enough that an idle agent
/// session is not cut off, and finite enough that an abandoned machine is not a permanent leak. It
/// also exceeds the longest request a host serves, so stamping one when it is accepted is enough
/// to keep the machine for all of it.
const CEILING: Duration = Duration::from_mins(30);
/// How often the idle check runs.
const TICK: Duration = Duration::from_secs(15);

/// Notes that the machine is in use now.
pub(super) fn stamp(activity: &AtomicU64, started: Instant) {
    activity.store(started.elapsed().as_secs(), Ordering::Relaxed);
}

/// Whether nothing has used the machine for [`CEILING`].
pub(super) fn expired(activity: &AtomicU64, started: Instant) -> bool {
    let last = activity.load(Ordering::Relaxed);
    started.elapsed().as_secs().saturating_sub(last) >= CEILING.as_secs()
}

/// Asks the serve loop to end once the machine is idle, for as long as this host runs.
///
/// A host whose socket name was removed can no longer be asked by anyone, this watcher included,
/// so `listener`, a second handle to the same socket, is shut down instead: the loop's accept then
/// fails, and it releases the machine on its way out.
pub(super) fn watch(
    socket: PathBuf,
    listener: Option<UnixListener>,
    activity: Arc<AtomicU64>,
    started: Instant,
) {
    let _ignored = thread::Builder::new()
        .name("soma-machine-idle".to_owned())
        .spawn(move || {
            loop {
                thread::sleep(TICK);
                if !expired(&activity, started) {
                    continue;
                }
                match UnixStream::connect(&socket) {
                    Ok(mut stream) => {
                        let _ignored = channel::write_line(&mut stream, &Call::Shutdown);
                    }
                    Err(error)
                        if matches!(
                            error.kind(),
                            ErrorKind::NotFound | ErrorKind::ConnectionRefused
                        ) =>
                    {
                        if let Some(listener) = listener {
                            // The standard library offers `shutdown` only on a stream; it is the
                            // same call on any socket.
                            let _ignored =
                                UnixStream::from(OwnedFd::from(listener)).shutdown(Shutdown::Both);
                        }
                        return;
                    }
                    // This process could not connect just now, which the next tick may.
                    Err(_) => {}
                }
            }
        });
}
