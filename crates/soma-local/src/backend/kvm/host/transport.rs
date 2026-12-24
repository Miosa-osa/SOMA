//! Bounded request and response transport for one hosted machine.
//!
//! A host serves one caller at a time, so a call can find it busy for as long as an hour: with a
//! checkpoint, with a workspace change, or with a request whose caller has died. A caller that
//! had already sent its request could not give up without leaving it behind to be served later,
//! and could not tell a request that never began from one that hung. So a request is sent only
//! once the host is listening to this caller ([`take_turn`]), and the wait for its answer starts
//! there.

use std::{
    io::{BufReader, ErrorKind, Read as _, Write as _},
    os::unix::net::UnixStream,
    path::Path,
    time::Duration,
};

use rustix::net::sockopt;
use soma::{BackendFailureKind, InstanceId};

use super::{Answer, Call, HostFailure, channel};

const UNAVAILABLE: HostFailure = HostFailure::Refused(BackendFailureKind::Unavailable);

/// Sends `call` when the host's turn comes, within `turn`, and reads its answer `within` that
/// long from then on.
pub(super) fn ask(
    directory: &Path,
    instance: &InstanceId,
    call: &Call,
    turn: Duration,
    within: Duration,
) -> Result<Answer, HostFailure> {
    read_answer(&open(directory, instance, call, turn, within)?)
}

/// Connects, waits up to `turn` for the host to listen to this caller, and sends `call`.
///
/// # Errors
///
/// [`BackendFailureKind::MachineBusy`] when the host was busy for all of `turn`. The call was
/// not sent, so no host of any build ever serves it.
pub(super) fn open(
    directory: &Path,
    instance: &InstanceId,
    call: &Call,
    turn: Duration,
    within: Duration,
) -> Result<UnixStream, HostFailure> {
    let mut stream = channel::connect(directory, instance)?;
    take_turn(&mut stream, turn)?;
    stream
        .set_read_timeout(Some(within))
        .and_then(|()| stream.set_write_timeout(Some(within)))
        .map_err(|_| UNAVAILABLE)?;
    channel::write_line(&mut stream, call).map_err(|()| UNAVAILABLE)?;
    Ok(stream)
}

/// Waits until the host at the other end has begun to read what this caller sends.
///
/// The blanks written here are twice what the socket can hold unread, so the write ends only
/// once the host has read some of them, which it does when it accepts this caller and not
/// before. Blanks before a JSON value mean nothing, and blanks alone are a line that every build
/// of the host drops, so this needs no answer from the host and works with one of any build. The
/// host then waits thirty seconds for the rest of the line.
fn take_turn(stream: &mut UnixStream, turn: Duration) -> Result<(), HostFailure> {
    // The smallest buffer the kernel allows, so that few blanks fill it. One that cannot be
    // made smaller only takes more of them.
    let usual = sockopt::socket_send_buffer_size(&*stream).map_err(|_| UNAVAILABLE)?;
    let _ignored = sockopt::set_socket_send_buffer_size(&*stream, 1);
    let held = sockopt::socket_send_buffer_size(&*stream).map_err(|_| UNAVAILABLE)?;
    stream
        .set_write_timeout(Some(turn))
        .map_err(|_| UNAVAILABLE)?;
    let taken = stream.write_all(&vec![b' '; held.saturating_mul(2)]);
    // The kernel doubles what it is given.
    let _ignored = sockopt::set_socket_send_buffer_size(&*stream, usual / 2);
    taken.map_err(|error| match error.kind() {
        ErrorKind::WouldBlock | ErrorKind::TimedOut => {
            HostFailure::Refused(BackendFailureKind::MachineBusy)
        }
        _ => UNAVAILABLE,
    })
}

/// Sends `call` at once and reads its answer, for a listener that is never busy for long.
pub(super) fn exchange(stream: &mut UnixStream, call: &Call) -> Result<Answer, HostFailure> {
    channel::write_line(stream, call).map_err(|()| UNAVAILABLE)?;
    read_answer(stream)
}

/// Reads the one line that answers a call.
pub(super) fn read_answer(stream: &UnixStream) -> Result<Answer, HostFailure> {
    channel::read_line::<Answer>(&mut BufReader::new(stream)).ok_or(UNAVAILABLE)
}

/// Wait for the host to close the connection on its way out.
pub(super) fn await_close(stream: &mut UnixStream) -> Result<(), HostFailure> {
    let mut remainder = [0u8; 1];
    match stream.read(&mut remainder) {
        Ok(0) => Ok(()),
        _ => Err(HostFailure::Refused(BackendFailureKind::CleanupFailure)),
    }
}
