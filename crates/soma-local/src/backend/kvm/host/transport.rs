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
    time::{Duration, Instant},
};

use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    io::Errno,
    net::sockopt,
};
use soma::{BackendFailureKind, FileCaller, InstanceId};

use super::{Answer, Call, HostFailure, channel, serve::REQUEST_CEILING};

const UNAVAILABLE: HostFailure = HostFailure::Refused(BackendFailureKind::Unavailable);
/// What everything that fails before the first byte of a call answers, whatever failed.
///
/// The host saw no request, so its machine is as it was, and a caller that read this as an outcome
/// nobody observed would release a healthy machine for it. A host that is gone is not hidden by
/// it: the same call sent again finds nobody listening.
pub(super) const NOT_SENT: HostFailure = HostFailure::Refused(BackendFailureKind::MachineBusy);

/// How long a call waits for its turn before it asks whether its caller is still there, and how
/// often it asks again.
const CALLER_CHECK: Duration = Duration::from_millis(100);

/// How much of the time the host waits for the call, once it listens, what is done before the call
/// may use ([`ask_once`]).
///
/// It is half of what a host of any build waits. A call sent close to the end of that could be
/// given up by the host unread, and its caller could not tell that from an outcome nobody saw.
const BEGIN_CEILING: Duration = if cfg!(test) {
    Duration::from_secs(1)
} else {
    Duration::from_secs(15)
};
const _: () = assert!(BEGIN_CEILING.as_secs() * 2 <= REQUEST_CEILING.as_secs());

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

/// [`ask`], given up like a call whose turn does not come when `caller` goes away before it does.
pub(super) fn ask_for(
    caller: Option<&FileCaller>,
    directory: &Path,
    instance: &InstanceId,
    call: &Call,
    turn: Duration,
    within: Duration,
) -> Result<Answer, HostFailure> {
    read_answer(&open_for(caller, directory, instance, call, turn, within)?)
}

/// [`ask`], calling `begin` between the host's turn and the first word of the call. One that fails,
/// or that takes longer than [`BEGIN_CEILING`], gives the call up with nothing sent.
pub(super) fn ask_once(
    begin: &dyn Fn() -> Result<(), BackendFailureKind>,
    directory: &Path,
    instance: &InstanceId,
    call: &Call,
    turn: Duration,
    within: Duration,
) -> Result<Answer, HostFailure> {
    let mut stream = reach(None, directory, instance, turn, within)?;
    let listening = Instant::now();
    begin().map_err(HostFailure::Refused)?;
    if listening.elapsed() >= BEGIN_CEILING {
        return Err(NOT_SENT);
    }
    exchange(&mut stream, call)
}

/// Connects, waits up to `turn` for the host to listen to this caller, and sends `call`.
///
/// # Errors
///
/// [`NOT_SENT`] when the host was busy for all of `turn`, or anything else failed before the call
/// was begun: no host of any build ever serves it. A call that was cut short while it was sent may
/// have been read, and is [`BackendFailureKind::Unavailable`].
pub(super) fn open(
    directory: &Path,
    instance: &InstanceId,
    call: &Call,
    turn: Duration,
    within: Duration,
) -> Result<UnixStream, HostFailure> {
    open_for(None, directory, instance, call, turn, within)
}

/// [`open`], given up like a call whose turn does not come when `caller` goes away before it does.
pub(super) fn open_for(
    caller: Option<&FileCaller>,
    directory: &Path,
    instance: &InstanceId,
    call: &Call,
    turn: Duration,
    within: Duration,
) -> Result<UnixStream, HostFailure> {
    let mut stream = reach(caller, directory, instance, turn, within)?;
    channel::write_line(&mut stream, call).map_err(|()| UNAVAILABLE)?;
    Ok(stream)
}

/// Connects and waits up to `turn` for the host to listen, with nothing of a call sent yet.
pub(super) fn reach(
    caller: Option<&FileCaller>,
    directory: &Path,
    instance: &InstanceId,
    turn: Duration,
    within: Duration,
) -> Result<UnixStream, HostFailure> {
    let mut stream = channel::connect(directory, instance)?;
    take_turn(&mut stream, turn, caller)?;
    stream
        .set_read_timeout(Some(within))
        .and_then(|()| stream.set_write_timeout(Some(within)))
        .map_err(|_| NOT_SENT)?;
    Ok(stream)
}

/// Waits until the host at the other end has begun to read what this caller sends.
///
/// The blanks written here are twice what the socket can hold unread, so the write ends only
/// once the host has read some of them, which it does when it accepts this caller and not
/// before. Blanks before a JSON value mean nothing, and blanks alone are a line that every build
/// of the host drops, so this needs no answer from the host and works with one of any build. The
/// host then waits thirty seconds for the rest of the line.
///
/// `turn` is one deadline over all of the blanks. A write timeout on the socket is not: the
/// kernel starts it again for every piece it queues, so a wait that ended in it lasted twice as
/// long as it was given.
///
/// A `caller` that goes away while this waits gives the call up, before a word of it is sent.
fn take_turn(
    stream: &mut UnixStream,
    turn: Duration,
    caller: Option<&FileCaller>,
) -> Result<(), HostFailure> {
    // The smallest buffer the kernel allows, so that few blanks fill it. One that cannot be
    // made smaller only takes more of them.
    let usual = sockopt::socket_send_buffer_size(&*stream).map_err(|_| NOT_SENT)?;
    let _ignored = sockopt::set_socket_send_buffer_size(&*stream, 1);
    let held = sockopt::socket_send_buffer_size(&*stream).map_err(|_| NOT_SENT)?;
    stream.set_nonblocking(true).map_err(|_| NOT_SENT)?;
    let blanks = vec![b' '; held.saturating_mul(2)];
    write_within(stream, &blanks, Instant::now(), turn, caller)?;
    // The kernel doubles what it is given.
    let _ignored = sockopt::set_socket_send_buffer_size(&*stream, usual / 2);
    stream.set_nonblocking(false).map_err(|_| NOT_SENT)
}

/// Writes all of `bytes` to a stream that does not block, or gives up `turn` after `started`, or
/// when `caller` is gone and it had to wait.
fn write_within(
    stream: &mut UnixStream,
    mut bytes: &[u8],
    started: Instant,
    turn: Duration,
    caller: Option<&FileCaller>,
) -> Result<(), HostFailure> {
    let given_up = || started.elapsed() >= CALLER_CHECK && caller.is_some_and(FileCaller::is_gone);
    while !bytes.is_empty() {
        match stream.write(bytes) {
            Ok(0) => return Err(NOT_SENT),
            Ok(written) => bytes = bytes.get(written..).unwrap_or_default(),
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(error) if error.kind() == ErrorKind::WouldBlock => {
                let left = turn.saturating_sub(started.elapsed());
                if left.is_zero() || given_up() {
                    return Err(NOT_SENT);
                }
                let left = caller.map_or(left, |_| left.min(CALLER_CHECK));
                let left = Timespec::try_from(left).map_err(|_| NOT_SENT)?;
                // A wait that ends for any reason is followed by a write, which says why.
                match poll(&mut [PollFd::new(&*stream, PollFlags::OUT)], Some(&left)) {
                    Ok(_) | Err(Errno::INTR) => {}
                    Err(_) => return Err(NOT_SENT),
                }
            }
            Err(_) => return Err(NOT_SENT),
        }
    }
    if given_up() { Err(NOT_SENT) } else { Ok(()) }
}

/// Sends `call` at once and reads its answer, to a listener that is never busy for long or whose
/// turn has come.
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
