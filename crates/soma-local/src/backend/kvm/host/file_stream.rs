//! Persistent binary-framed filesystem stream between `soma-api` and `machine-host`.
//!
//! Each 4 MiB transfer previously opened a fresh Unix socket, probed with blank spaces, and
//! serialized every byte as a JSON integer array (~15.2 MiB per chunk). Upgrading once via
//! `Call::FileStream` switches the socket to [`crate::file_wire`] binary framing and keeps it
//! pooled across consecutive chunks. Between requests the host polls both the stream and its
//! main listener so any other caller (`Inspect`, `Execute`, `Resize`, `Cleanup`, `Shutdown`)
//! preempts the idle stream immediately: the host writes a single yield byte (`0x00`) before
//! closing, proving to the client that no request was read and allowing a safe retry.

mod server;

pub(super) use server::serve;

use std::{
    collections::HashMap,
    io::{ErrorKind, Read as _},
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex, PoisonError},
    time::{Duration, Instant},
};

use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    net::sockopt,
};
use soma::{BackendFailureKind, FileAnswer, FileCaller, FileOperation, InstanceId};

use crate::file_wire::{self, FileWireReply, ReplyFrame, YIELD_MAGIC};

use super::{
    Answer, Call, HostFailure, TURN_CEILING, channel,
    deadline_io::{DeadlineReader, DeadlineWriter},
    transport,
    wire::Refusal,
};

const UNAVAILABLE: HostFailure = HostFailure::Refused(BackendFailureKind::Unavailable);
/// Maximum idle time the client keeps a pooled `FileStream` before reopening.
const CLIENT_POOL_TTL: Duration = Duration::from_secs(10);
/// Maximum number of idle `FileStream` sockets cached across sandboxes in one `soma-api` process.
const MAX_POOLED_STREAMS: usize = 128;
/// Socket buffer hint for bulk 4 MiB transfers (best-effort; kernel clamps to `rmem_max`/`wmem_max`).
const SOCKET_BUFFER_BYTES: usize = 1024 * 1024;
/// Longest JSON answer line expected when negotiating `Call::FileStream`.
const MAX_HANDSHAKE_ANSWER: usize = 4096;

struct PooledStream {
    stream: UnixStream,
    idle_since: Instant,
}

fn pool() -> std::sync::MutexGuard<'static, HashMap<PathBuf, PooledStream>> {
    static POOL: LazyLock<Mutex<HashMap<PathBuf, PooledStream>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));
    POOL.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Drops any cached `FileStream` for `instance` (called on cleanup, suspend, or release).
pub(super) fn evict(directory: &Path, instance: &InstanceId) {
    let key = channel::socket_path(directory, instance);
    pool().remove(&key);
}

/// Sends one filesystem operation using a pooled binary `FileStream`, falling back to legacy
/// JSON `Call::File` when talking to an older `machine-host` binary.
pub(super) fn call(
    directory: &Path,
    instance: &InstanceId,
    operation: &FileOperation,
    caller: Option<&FileCaller>,
    ceiling: Duration,
) -> Result<FileAnswer, HostFailure> {
    if caller.is_some_and(FileCaller::is_gone) {
        return Err(transport::NOT_SENT);
    }
    let key = channel::socket_path(directory, instance);
    if let Some(mut stream) = take_pooled(&key) {
        match exchange_binary(&mut stream, operation, ceiling) {
            Ok(BinaryOutcome::Reply(result)) => {
                put_pooled(key, stream);
                return result;
            }
            Ok(BinaryOutcome::Yielded) => {}
            Err(failure) => return Err(failure),
        }
    }
    // Another caller can connect between `Answer::FileStreamed` and the first binary op,
    // causing the host to yield before reading anything; retry once while the caller stays.
    for attempt in 0..2 {
        if attempt > 0 && caller.is_some_and(FileCaller::is_gone) {
            return Err(transport::NOT_SENT);
        }
        match open_stream(caller, directory, instance, TURN_CEILING, ceiling)? {
            OpenOutcome::Stream(mut stream) => {
                match exchange_binary(&mut stream, operation, ceiling) {
                    Ok(BinaryOutcome::Reply(result)) => {
                        put_pooled(key, stream);
                        return result;
                    }
                    Ok(BinaryOutcome::Yielded) if attempt == 0 => {}
                    Ok(BinaryOutcome::Yielded) => return Err(transport::NOT_SENT),
                    Err(failure) => return Err(failure),
                }
            }
            OpenOutcome::LegacyHost => {
                return legacy_call(caller, directory, instance, operation, ceiling);
            }
        }
    }
    Err(transport::NOT_SENT)
}

enum OpenOutcome {
    Stream(UnixStream),
    LegacyHost,
}

enum BinaryOutcome {
    Yielded,
    Reply(Result<FileAnswer, HostFailure>),
}

fn open_stream(
    caller: Option<&FileCaller>,
    directory: &Path,
    instance: &InstanceId,
    turn: Duration,
    within: Duration,
) -> Result<OpenOutcome, HostFailure> {
    let mut stream = transport::reach(caller, directory, instance, turn, within)?;
    let upgrade = Call::FileStream {
        instance_id: instance.clone(),
    };
    channel::write_line(&mut stream, &upgrade).map_err(|()| UNAVAILABLE)?;
    let Some(line) = read_exact_line(&mut stream) else {
        // An older machine-host drops the connection on an unknown `Call` variant without acting.
        return Ok(OpenOutcome::LegacyHost);
    };
    match serde_json::from_slice::<Answer>(&line) {
        Ok(Answer::FileStreamed) => {
            tune_buffers(&stream);
            Ok(OpenOutcome::Stream(stream))
        }
        Ok(Answer::Refused(refusal)) => {
            let kind: BackendFailureKind = refusal.into();
            if kind == BackendFailureKind::Unsupported {
                Ok(OpenOutcome::LegacyHost)
            } else {
                Err(HostFailure::Refused(kind))
            }
        }
        _ => Err(UNAVAILABLE),
    }
}

fn legacy_call(
    caller: Option<&FileCaller>,
    directory: &Path,
    instance: &InstanceId,
    operation: &FileOperation,
    ceiling: Duration,
) -> Result<FileAnswer, HostFailure> {
    let call = Call::File {
        instance_id: instance.clone(),
        operation: operation.clone(),
    };
    match transport::ask_for(caller, directory, instance, &call, TURN_CEILING, ceiling)? {
        Answer::FileAnswered { answer } => Ok(answer),
        Answer::Refused(refusal) => Err(HostFailure::Refused(refusal.into())),
        _ => Err(HostFailure::Refused(BackendFailureKind::GuestFailure)),
    }
}

fn exchange_binary(
    stream: &mut UnixStream,
    operation: &FileOperation,
    ceiling: Duration,
) -> Result<BinaryOutcome, HostFailure> {
    if let Err(error) =
        file_wire::write_operation(&mut DeadlineWriter::new(stream, ceiling), operation)
    {
        if matches!(
            error.kind(),
            ErrorKind::BrokenPipe | ErrorKind::ConnectionReset
        ) && peek_yield_byte(stream)
        {
            return Ok(BinaryOutcome::Yielded);
        }
        return Err(UNAVAILABLE);
    }
    match file_wire::read_reply::<Refusal>(&mut DeadlineReader::new(stream, ceiling)) {
        Ok(ReplyFrame::Yielded) => Ok(BinaryOutcome::Yielded),
        Ok(ReplyFrame::Reply(FileWireReply::Answered(answer))) => {
            Ok(BinaryOutcome::Reply(Ok(answer)))
        }
        Ok(ReplyFrame::Reply(FileWireReply::Refused(refusal))) => Ok(BinaryOutcome::Reply(Err(
            HostFailure::Refused(refusal.into()),
        ))),
        Err(_) => Err(UNAVAILABLE),
    }
}

fn take_pooled(key: &Path) -> Option<UnixStream> {
    let entry = pool().remove(key)?;
    if entry.idle_since.elapsed() >= CLIENT_POOL_TTL {
        return None;
    }
    stream_is_clean(&entry.stream).then_some(entry.stream)
}

fn put_pooled(key: PathBuf, stream: UnixStream) {
    let mut guard = pool();
    guard.retain(|_, entry| entry.idle_since.elapsed() < CLIENT_POOL_TTL);
    if guard.len() >= MAX_POOLED_STREAMS
        && let Some(oldest) = guard
            .iter()
            .min_by_key(|(_, entry)| entry.idle_since)
            .map(|(path, _)| path.clone())
    {
        guard.remove(&oldest);
    }
    guard.insert(
        key,
        PooledStream {
            stream,
            idle_since: Instant::now(),
        },
    );
}

/// Returns `true` only when no unread yield byte, EOF, or socket error is already pending.
fn stream_is_clean(stream: &UnixStream) -> bool {
    let zero = Timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    let mut fds = [PollFd::new(
        stream,
        PollFlags::IN | PollFlags::HUP | PollFlags::ERR,
    )];
    matches!(poll(&mut fds, Some(&zero)), Ok(0))
}

fn peek_yield_byte(stream: &mut UnixStream) -> bool {
    let zero = Timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    let mut fds = [PollFd::new(&*stream, PollFlags::IN)];
    if !matches!(poll(&mut fds, Some(&zero)), Ok(ready) if ready > 0 && fds[0].revents().contains(PollFlags::IN))
    {
        return false;
    }
    let _ignored = stream.set_read_timeout(Some(Duration::from_millis(50)));
    let mut byte = [0_u8; 1];
    matches!(stream.read(&mut byte), Ok(1) if byte[0] == YIELD_MAGIC)
}

fn read_exact_line(stream: &mut UnixStream) -> Option<Vec<u8>> {
    let mut line = Vec::new();
    let mut byte = [0_u8; 1];
    while line.len() < MAX_HANDSHAKE_ANSWER {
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

fn tune_buffers(stream: &UnixStream) {
    let _ignored = sockopt::set_socket_send_buffer_size(stream, SOCKET_BUFFER_BYTES);
    let _ignored = sockopt::set_socket_recv_buffer_size(stream, SOCKET_BUFFER_BYTES);
}

#[cfg(test)]
mod tests;
