//! The second way into a machine host: a socket on which a close is answered while the host's
//! own socket waits behind a command.
//!
//! It takes one request, a deny for the Instance this host holds, and nothing else. It is named
//! by the Instance as the host's socket is, bound and unlinked under the same directory lock,
//! and served by a thread that holds no machine.

use std::{
    io::{ErrorKind, Read as _},
    net::Shutdown,
    os::{
        fd::OwnedFd,
        unix::net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    sync::Arc,
    thread,
    time::Duration,
};

use soma::{BackendFailureKind, InstanceId};

use super::{Shared, locked};
use crate::{
    EgressSetFailure,
    backend::kvm::host::{
        HostFailure, channel,
        transport::exchange,
        wire::{Answer, Call},
    },
};

/// How long the door waits for a caller that has connected to state its request, all of it, and
/// then to take the answer.
///
/// The door serves one caller at a time, so this is how long one can keep the next from it.
const HEARING: Duration = Duration::from_secs(5);
/// The longest request the door reads. A deny names an Instance and little else.
const MAX_REQUEST_BYTES: u64 = 4096;
/// How long the door waits before it accepts again after an accept that failed.
const PAUSE: Duration = Duration::from_millis(100);

/// Where the door of the host listening at `socket` is.
///
/// As long as the host's own name, so a directory that can address a host can address its door.
pub(in crate::backend::kvm::host) fn path(socket: &Path) -> PathBuf {
    socket.with_extension("deny")
}

/// The bound door, removed when the host stops serving.
pub(super) struct Door {
    name: PathBuf,
    listener: UnixListener,
}

impl Door {
    pub(super) fn open(socket: &Path, instance: &InstanceId, shared: &Arc<Shared>) -> Option<Self> {
        let name = path(socket);
        let listener = channel::bind(&name).ok()?;
        // Dropped, and with it the name, when the thread below cannot be started.
        let door = Self { name, listener };
        let accepting = door.listener.try_clone().ok()?;
        let (instance, shared) = (instance.clone(), Arc::clone(shared));
        thread::Builder::new()
            .name("soma-egress-door".to_owned())
            .spawn(move || {
                for accepted in accepting.incoming() {
                    if locked(&shared.state).ended {
                        return;
                    }
                    match accepted {
                        Ok(mut stream) => answer(&mut stream, &instance, &shared),
                        // This process could not accept just now, which the next try may.
                        Err(_) => thread::sleep(PAUSE),
                    }
                }
            })
            .ok()?;
        Some(door)
    }
}

impl Drop for Door {
    fn drop(&mut self) {
        channel::unbind(&self.name, &self.listener);
        if let Ok(listener) = self.listener.try_clone() {
            // The standard library offers `shutdown` only on a stream; it is the same call on
            // any socket, and it ends the accept the door's thread is waiting in.
            let _ignored = UnixStream::from(OwnedFd::from(listener)).shutdown(Shutdown::Both);
        }
    }
}

fn answer(stream: &mut UnixStream, instance: &InstanceId, shared: &Shared) {
    if stream.set_write_timeout(Some(HEARING)).is_err() {
        return;
    }
    let Some(call) = channel::hear::<Call>(stream, HEARING, MAX_REQUEST_BYTES) else {
        return;
    };
    let answer = match call {
        Call::SetEgress {
            instance_id,
            request,
        } if !request.open => {
            if &instance_id == instance {
                match shared.deny(false) {
                    Ok(outcome) => Answer::EgressSet(outcome),
                    Err(failure) => Answer::EgressRefused(failure),
                }
            } else {
                Answer::EgressRefused(EgressSetFailure::NotFound)
            }
        }
        _ => Answer::Refused(BackendFailureKind::Unsupported.into()),
    };
    let _ignored = channel::write_line(stream, &answer);
}

/// Sends a close to the door of the host holding `instance`; `None` when no door answers there,
/// which is a host built before the door, or one whose machine holds no window.
pub(in crate::backend::kvm::host) fn knock(
    directory: &Path,
    instance: &InstanceId,
    call: &Call,
    within: Duration,
) -> Option<Result<Answer, HostFailure>> {
    let unavailable = HostFailure::Refused(BackendFailureKind::Unavailable);
    let mut stream = match UnixStream::connect(path(&channel::socket_path(directory, instance))) {
        Ok(stream) => stream,
        Err(error)
            if matches!(
                error.kind(),
                ErrorKind::NotFound | ErrorKind::ConnectionRefused
            ) =>
        {
            return None;
        }
        Err(_) => return Some(Err(unavailable)),
    };
    let timed = stream
        .set_read_timeout(Some(within))
        .and_then(|()| stream.set_write_timeout(Some(within)));
    Some(match timed {
        Ok(()) => exchange(&mut stream, call),
        Err(_) => Err(unavailable),
    })
}

/// Whether the caller on `stream` has stopped waiting for its answer.
///
/// A caller sends one line and then only reads, so the end of its stream is all there is left to
/// read from one that has gone. Anything else, a caller still waiting included, is not that.
pub(super) fn hung_up(stream: &mut UnixStream) -> bool {
    if stream.set_nonblocking(true).is_err() {
        return false;
    }
    let gone = matches!(stream.read(&mut [0_u8; 1]), Ok(0));
    stream.set_nonblocking(false).is_err() || gone
}
