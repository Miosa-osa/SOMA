//! How a host leaves, and what keeps it once its machine is gone.
//!
//! The broker may answer that a release is not complete, or not answer at all. Which bundle that
//! was is known only here, so a host that left then would leave nobody to ask again: the next
//! destroy would find no host, and be recorded as complete over a bundle the broker still holds.
//! So the host stays with its name, without a machine, and asks again by itself and whenever it is
//! asked to clean up, until the broker confirms. It does not stay for good: after [`PATIENCE`] it
//! says so and leaves, and what is left is the broker's own reconciliation's to end.

use std::{
    io::ErrorKind,
    os::{
        fd::OwnedFd,
        unix::net::{UnixListener, UnixStream},
    },
    path::Path,
    time::{Duration, Instant},
};

use soma::{CleanupDisposition, InstanceId};

use super::super::{
    channel, window,
    wire::{Answer, Call},
};
use super::{RELEASED, accept, requests};
use crate::backend::kvm::{KvmBackend, held};

/// How long a host stays for a release the broker has not confirmed.
const PATIENCE: Duration = Duration::from_mins(10);

/// How often it asks again by itself.
const AGAIN: Duration = Duration::from_secs(30);

/// Ends a host whose machine is released; `caller` is the connection of the cleanup or
/// the inspection that ended it.
///
/// A caller waits for its connection to close. It closes once the guest can no longer run, rather
/// than when the VM's memory has been returned.
pub(super) fn leave(
    listener: &UnixListener,
    socket: &Path,
    (backend, instance): (&mut KvmBackend, &InstanceId),
    watch: window::Watch,
    mut caller: Option<UnixStream>,
) -> i32 {
    if backend.owes_network() {
        // A cleanup has its answer, which says that the network is not released. An inspection has
        // none, and reads the close as an unavailable machine.
        drop(caller.take());
        held::finish_released();
        caller = settle(listener, socket, backend, instance);
    }
    // The address is released before the caller reads that this host is gone. The same Instance
    // can be bound right after that, and only one host owns its pathname.
    watch.retire(socket, listener);
    drop(caller);
    held::finish_released();
    RELEASED
}

/// Asks the broker again until it confirms, the listener fails, or the patience runs out, and
/// returns the connection of the cleanup that ended it, if one did.
pub(super) fn settle(
    listener: &UnixListener,
    socket: &Path,
    backend: &mut KvmBackend,
    instance: &InstanceId,
) -> Option<UnixStream> {
    settle_within(listener, socket, backend, instance, (AGAIN, PATIENCE))
}

/// The same, asking by itself every `again` and leaving after `patience`.
fn settle_within(
    listener: &UnixListener,
    socket: &Path,
    backend: &mut KvmBackend,
    instance: &InstanceId,
    (again, patience): (Duration, Duration),
) -> Option<UnixStream> {
    // The standard library offers a timeout only on a stream; it is the same option on any
    // socket, and it bounds the accept below.
    let bounded = listener.try_clone().and_then(|listener| {
        UnixStream::from(OwnedFd::from(listener)).set_read_timeout(Some(again))
    });
    let end = Instant::now() + patience;
    let mut asked = Instant::now();
    while bounded.is_ok() && Instant::now() < end {
        match listener.accept() {
            Ok((stream, _)) => match requests::receive(&stream) {
                Some(Call::Cleanup {
                    instance_id,
                    forced,
                }) => {
                    let force = requests::force_for(forced);
                    let answer = requests::release(backend, &instance_id, force, socket);
                    let _ignored = channel::answer(&stream, &answer);
                    if !backend.owes_network() {
                        return Some(stream);
                    }
                }
                // There is no machine left to end, or to start again.
                Some(Call::Shutdown | Call::GuestEnded { .. } | Call::WorkerEnded) | None => {}
                Some(call) => {
                    let answer: Answer = requests::perform(backend, call);
                    let _ignored = channel::answer(&stream, &answer);
                }
            },
            Err(error)
                if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {}
            Err(error) if accept::waited_out(&error) => {}
            Err(_) => break,
        }
        // Callers that keep coming must not keep the broker from being asked.
        if asked.elapsed() >= again {
            if backend.settle_network(instance) != CleanupDisposition::Incomplete {
                return None;
            }
            asked = Instant::now();
        }
    }
    eprintln!("soma: this host leaves a network whose release the broker did not confirm");
    None
}

#[cfg(test)]
mod tests;
