//! Both ends of a tunnel to a guest port.
//!
//! The caller asks the host that holds the sandbox. The host has the broker dial the guest from
//! inside its namespace, answers with one line, and from then on its end of that connection
//! carries the guest's stream: one thread per tunnel moves the bytes both ways ([`relay`]).
//!
//! The answer is read a byte at a time on the caller's side, so the line is consumed exactly and
//! the first bytes of the stream are never swallowed into a read buffer that is then dropped.

mod relay;

use std::{
    cell::RefCell,
    io::Read,
    net::Shutdown,
    os::{fd::OwnedFd, unix::net::UnixStream},
    path::Path,
    sync::{
        Arc, Weak,
        atomic::{AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use soma::InstanceId;

use super::{Answer, Call, HostFailure, channel, open};
use crate::TunnelFailure;

/// How long a caller waits for the host to listen to it, and then to dial the guest and answer.
const OPEN_CEILING: Duration = Duration::from_secs(5);
/// The longest answer line either side accepts.
const MAX_ANSWER: usize = 4096;
/// Tunnels one host relays at once: four times what one sandbox may hold by default, so the two
/// faces of the API and tunnels that are still ending fit beside each other.
const MAX_RELAYS: usize = 64;
/// How long a tunnel whose caller is gone may still pass on what that caller had sent, and wait for
/// the guest to end its side.
const DRAIN: Duration = Duration::from_secs(10);

/// Asks the host holding `instance` for a stream to `port` on its guest.
pub(crate) fn open_tunnel(
    directory: &Path,
    instance: &InstanceId,
    port: u16,
) -> Result<UnixStream, TunnelFailure> {
    let call = Call::Tunnel {
        instance_id: instance.clone(),
        port,
    };
    let mut stream =
        open(directory, instance, &call, OPEN_CEILING, OPEN_CEILING).map_err(|failure| {
            match failure {
                HostFailure::Absent => TunnelFailure::NotFound,
                HostFailure::Refused(_) => TunnelFailure::Unavailable,
            }
        })?;
    let line = read_exact_line(&mut stream).ok_or(TunnelFailure::Unavailable)?;
    match serde_json::from_slice::<Answer>(&line) {
        Ok(Answer::Tunneled) => {
            // The stream may idle for as long as its user does; the host ends it on close.
            stream
                .set_read_timeout(None)
                .and_then(|()| stream.set_write_timeout(None))
                .map_err(|_| TunnelFailure::Unavailable)?;
            Ok(stream)
        }
        Ok(Answer::TunnelRefused(failure)) => Err(failure),
        _ => Err(TunnelFailure::Unavailable),
    }
}

/// Reads up to and including the first newline, and no further.
fn read_exact_line(stream: &mut UnixStream) -> Option<Vec<u8>> {
    let mut line = Vec::new();
    let mut byte = [0_u8; 1];
    while line.len() < MAX_ANSWER {
        if stream.read(&mut byte).ok()? == 0 {
            return None;
        }
        if byte[0] == b'\n' {
            return Some(line);
        }
        line.push(byte[0]);
    }
    None
}

/// The tunnels one host relays now, each by the caller's stream its thread holds.
#[derive(Default)]
pub(super) struct Relays(RefCell<Vec<Weak<UnixStream>>>);

impl Relays {
    /// Ends every tunnel, because the guest they led to is gone.
    ///
    /// A guest that restarts in place says no goodbye on its connections, and the one that takes
    /// its address knows none of them, so a caller that only reads would wait for ever.
    pub(super) fn end_all(&self) {
        for caller in self.0.take().iter().filter_map(Weak::upgrade) {
            let _ignored = caller.shutdown(Shutdown::Both);
        }
    }

    /// Serves one tunnel call on the host: `dial`, answer, then relay in the background.
    ///
    /// The host accepts from one thread, so no other tunnel can start between the count and the
    /// entry made here. `activity` is stamped as bytes move, so a stream that is in use keeps the
    /// host from being reaped as idle.
    pub(super) fn serve(
        &self,
        caller: UnixStream,
        dial: impl FnOnce() -> Result<OwnedFd, TunnelFailure>,
        activity: &Arc<AtomicU64>,
        started: Instant,
    ) {
        let caller = Arc::new(caller);
        if let Err(failure) = self.start(&caller, dial, activity, started) {
            let _ignored = channel::answer(&caller, &Answer::TunnelRefused(failure));
        }
    }

    fn start(
        &self,
        caller: &Arc<UnixStream>,
        dial: impl FnOnce() -> Result<OwnedFd, TunnelFailure>,
        activity: &Arc<AtomicU64>,
        started: Instant,
    ) -> Result<(), TunnelFailure> {
        let mut relayed = self.0.borrow_mut();
        relayed.retain(|caller| caller.strong_count() > 0);
        if relayed.len() >= MAX_RELAYS {
            return Err(TunnelFailure::Limit);
        }
        let guest = dial()?;
        let entry = Arc::downgrade(caller);
        let caller = Arc::clone(caller);
        let activity = Arc::clone(activity);
        // A host with no thread to give refuses this tunnel and keeps its machine.
        thread::Builder::new()
            .name("soma-tunnel".to_owned())
            .spawn(move || {
                if channel::answer(&caller, &Answer::Tunneled).is_ok() {
                    relay::relay(&*caller, &guest, DRAIN, || {
                        activity.store(started.elapsed().as_secs(), Ordering::Relaxed);
                    });
                }
            })
            .map(|_thread| relayed.push(entry))
            .map_err(|_| TunnelFailure::Unavailable)
    }
}

#[cfg(test)]
mod tests;
