//! Host-side loop for a persistent binary-framed filesystem stream.

use std::{
    os::unix::net::{UnixListener, UnixStream},
    sync::atomic::AtomicU64,
    time::{Duration, Instant},
};

use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    io::Errno,
};
use soma::{BackendFailureKind, InstanceId};

use crate::{
    backend::kvm::KvmBackend,
    file_wire::{self, FileWireReply},
};

use super::super::{
    Answer, channel,
    deadline_io::{DeadlineReader, DeadlineWriter},
    serve::{REQUEST_CEILING, idle},
    window,
    wire::Refusal,
};
use super::tune_buffers;

/// Maximum idle time a host holds a `FileStream` open waiting for the next chunk.
const SERVER_IDLE_TIMEOUT: Duration = if cfg!(test) {
    Duration::from_millis(200)
} else {
    Duration::from_secs(2)
};

enum WaitOutcome {
    Ready,
    Yield,
    Closed,
}

/// Upgrades `stream` into binary `FileStream` mode and serves operations until idle, closed, or
/// preempted by another connection waiting on `listener`.
pub(in crate::backend::kvm::host) fn serve(
    backend: &mut KvmBackend,
    stream: &mut UnixStream,
    (target, instance): (&InstanceId, &InstanceId),
    listener: &UnixListener,
    watch: &window::Watch,
    (activity, started): (&AtomicU64, Instant),
) {
    if target != instance {
        let _ignored = channel::answer(
            stream,
            &Answer::Refused(Refusal::from(BackendFailureKind::Unavailable)),
        );
        return;
    }
    if channel::answer(stream, &Answer::FileStreamed).is_err() {
        return;
    }
    tune_buffers(stream);
    loop {
        match wait_next_request(stream, listener) {
            WaitOutcome::Ready => {}
            WaitOutcome::Yield => {
                let _ignored = file_wire::write_yield(stream);
                return;
            }
            WaitOutcome::Closed => return,
        }
        let Ok(operation) =
            file_wire::read_operation(&mut DeadlineReader::new(stream, REQUEST_CEILING))
        else {
            return;
        };
        idle::stamp(activity, started);
        watch.settle(backend, instance);
        let reply = match backend.file_resident(target, &operation) {
            Ok(answer) => FileWireReply::Answered(answer),
            Err(kind) => FileWireReply::Refused(Refusal::from(kind)),
        };
        if file_wire::write_reply(
            &mut DeadlineWriter::new(stream, channel::ANSWER_STALL),
            &reply,
        )
        .is_err()
        {
            return;
        }
        idle::stamp(activity, started);
    }
}

fn wait_next_request(stream: &UnixStream, listener: &UnixListener) -> WaitOutcome {
    let Ok(timeout) = Timespec::try_from(SERVER_IDLE_TIMEOUT) else {
        return WaitOutcome::Yield;
    };
    loop {
        let mut fds = [
            PollFd::new(stream, PollFlags::IN),
            PollFd::new(listener, PollFlags::IN),
        ];
        match poll(&mut fds, Some(&timeout)) {
            Ok(0) => return WaitOutcome::Yield,
            Ok(_) => {
                // Always yield to another waiting caller before reading another file chunk.
                if !fds[1].revents().is_empty() {
                    return WaitOutcome::Yield;
                }
                let revents = fds[0].revents();
                if revents.contains(PollFlags::IN) {
                    return WaitOutcome::Ready;
                }
                return WaitOutcome::Closed;
            }
            Err(Errno::INTR) => {}
            Err(_) => return WaitOutcome::Closed,
        }
    }
}
