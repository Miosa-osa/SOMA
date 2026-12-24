//! One call at a time: reading it, answering it, and the release that ends the host.

use std::{net::Shutdown, os::unix::net::UnixStream, time::Duration};

use soma::{BackendFailureKind, InstanceId};
use soma_guest::GuestCommand;

use crate::backend::kvm::{KvmBackend, lifecycle::Force};

use super::super::{
    channel,
    wire::{Answer, Call, MAX_LINE_BYTES},
};
use super::REQUEST_CEILING;

/// How long the host waits for a caller that takes nothing more of its answer.
///
/// The loop writes every answer itself, so a caller that stops reading and stays connected would
/// otherwise hold it for good, and with it the release of the machine. It is longer than the two
/// minutes for which the runner waits on its own reader before it drops output (ADR 0112), so a
/// caller that is only waiting is not given up.
const ANSWER_STALL: Duration = if cfg!(test) {
    Duration::from_millis(200)
} else {
    Duration::from_secs(150)
};

/// Hears the request of a caller that has connected, and bounds everything written back to it.
///
/// The bound is set here because every connection the loop answers passes through here. A tunnel
/// takes it off again once the connection carries the guest's stream.
pub(super) fn receive(stream: &UnixStream) -> Option<Call> {
    stream.set_write_timeout(Some(ANSWER_STALL)).ok()?;
    channel::hear(stream, REQUEST_CEILING, MAX_LINE_BYTES)
}

pub(super) fn perform(backend: &mut KvmBackend, call: Call) -> Answer {
    match call {
        Call::Execute {
            instance_id,
            program,
            arguments,
            timeout_ms,
            max_output_bytes,
        } => execute(
            backend,
            &instance_id,
            GuestCommand::new(program, arguments, timeout_ms, max_output_bytes).ok(),
        ),
        Call::ExecuteInContext {
            instance_id,
            program,
            arguments,
            timeout_ms,
            max_output_bytes,
            context,
        } => execute(
            backend,
            &instance_id,
            GuestCommand::new(program, arguments, timeout_ms, max_output_bytes)
                .and_then(|command| context.apply(command))
                .ok(),
        ),
        Call::File {
            instance_id,
            operation,
        } => match backend.file_resident(&instance_id, &operation) {
            Ok(answer) => Answer::FileAnswered { answer },
            Err(kind) => Answer::Refused(kind.into()),
        },
        Call::Pty {
            instance_id,
            operation,
        } => match backend.pty_resident(&instance_id, &operation) {
            Ok(answer) => Answer::PtyAnswered { answer },
            Err(kind) => Answer::Refused(kind.into()),
        },
        Call::Workspace {
            instance_id,
            request,
        } => {
            let result = soma_hostd::Request::decode(&request)
                .map_err(|_| BackendFailureKind::WorkloadRejected)
                .and_then(|request| backend.change_resident_workspace(&instance_id, request));
            match result {
                Ok(reply) => Answer::WorkspaceVolume(reply.encode()),
                Err(kind) => Answer::Refused(kind.into()),
            }
        }
        Call::Pause { instance_id } => match backend.pause_resident(&instance_id) {
            Ok(()) => Answer::Paused,
            Err(failure) => Answer::PauseRefused(failure),
        },
        Call::Resume { instance_id } => match backend.resume_resident(&instance_id) {
            Ok(()) => Answer::Resumed,
            Err(failure) => Answer::ResumeRefused(failure),
        },
        Call::Checkpoint {
            instance_id,
            operation_id,
        } => match backend.checkpoint_resident(&instance_id, &operation_id) {
            Ok(receipt) => Answer::Checkpointed(receipt),
            Err(failure) => Answer::CheckpointRefused(failure),
        },
        Call::Inspect { instance_id } => match backend.inspect_resident(&instance_id) {
            Ok((state, network)) => Answer::Inspected { state, network },
            Err(kind) => Answer::Refused(kind.into()),
        },
        // Both terminal calls are decided by the loop rather than here, because each ends the
        // process and only one of them answers first.
        Call::Resize {
            instance_id,
            request,
        } => match backend.resize_resident(&instance_id, request) {
            Ok(outcome) => Answer::Resized(outcome),
            Err(failure) => Answer::ResizeRefused(failure),
        },
        Call::Suspend {
            instance_id,
            staging,
        } => match backend.suspend_resident(&instance_id, staging) {
            Ok(true) => Answer::Suspended,
            Ok(false) => Answer::SuspendRefused,
            Err(kind) => Answer::Refused(kind.into()),
        },
        // An egress change is answered by the loop too, in the turn of the host's window watch.
        Call::Cleanup { .. }
        | Call::SetEgress { .. }
        | Call::Shutdown
        | Call::GuestEnded { .. }
        | Call::Tunnel { .. }
        | Call::ExecuteStreaming { .. } => Answer::Refused(BackendFailureKind::Unsupported.into()),
    }
}

fn execute(
    backend: &mut KvmBackend,
    instance: &InstanceId,
    command: Option<GuestCommand>,
) -> Answer {
    let Some(command) = command else {
        return Answer::Refused(BackendFailureKind::WorkloadRejected.into());
    };
    match backend.execute_resident(instance, command) {
        Ok((status, stdout, stderr)) => Answer::Executed {
            status,
            stdout,
            stderr,
        },
        Err(kind) => Answer::Refused(kind.into()),
    }
}

pub(super) const fn force_for(forced: bool) -> Force {
    if forced {
        Force::Immediately
    } else {
        Force::OnlyIfTheGuestWillNotLeave
    }
}

pub(super) fn release(
    backend: &mut KvmBackend,
    instance: &InstanceId,
    force: Force,
    socket: &std::path::Path,
) -> Answer {
    match super::jail_record::release(backend, instance, force, socket) {
        Ok(evidence) => Answer::Cleaned { evidence },
        Err(kind) => Answer::Refused(kind.into()),
    }
}

/// Answers one streaming command on the caller's connection: its chunks, then its end.
pub(super) fn stream(backend: &mut KvmBackend, stream: &mut UnixStream, call: Call) {
    let Call::ExecuteStreaming {
        instance_id,
        program,
        arguments,
        timeout_ms,
        max_output_bytes,
        context,
    } = call
    else {
        return;
    };
    let command = (program, arguments, timeout_ms, max_output_bytes);
    if let Some(answer) = stream_command(backend, stream, &instance_id, command, &context) {
        let _ignored = channel::write_line(stream, &answer);
    }
}

/// Runs one streaming command, writing each chunk to the caller's connection as it arrives, and
/// returns the one final answer, or nothing for a caller that did not take every chunk.
///
/// A caller that leaves or stops reading cannot abort the guest exchange half way, so a write
/// that failed ends its connection, further chunks are dropped, and the command still ends.
/// Such a caller is owed no final answer, and waiting to write one would hold the loop again.
fn stream_command(
    backend: &mut KvmBackend,
    stream: &mut UnixStream,
    instance_id: &InstanceId,
    (program, arguments, timeout_ms, max_output_bytes): (Vec<u8>, Vec<Vec<u8>>, u32, u64),
    context: &crate::backend::kvm::evidence::WireContext,
) -> Option<Answer> {
    let Ok(command) = GuestCommand::new(program, arguments, timeout_ms, max_output_bytes)
        .and_then(|command| context.clone().apply(command))
    else {
        return Some(Answer::Refused(BackendFailureKind::WorkloadRejected.into()));
    };
    let mut caller_gone = false;
    let mut sink = |channel: soma::OutputChannel, bytes: &[u8]| {
        if caller_gone {
            return;
        }
        let chunk = Answer::Chunk {
            channel: channel.into(),
            bytes: bytes.to_vec(),
        };
        if channel::write_line(stream, &chunk).is_err() {
            caller_gone = true;
            let _ignored = stream.shutdown(Shutdown::Both);
        }
    };
    let ended = backend.execute_resident_streaming(instance_id, command, &mut sink);
    if caller_gone {
        return None;
    }
    Some(match ended {
        Ok((status, stdout, stderr)) => Answer::StreamEnded {
            status,
            stdout_bytes: stdout.len() as u64,
            stderr_bytes: stderr.len() as u64,
        },
        Err(kind) => Answer::Refused(kind.into()),
    })
}

#[cfg(test)]
mod unread_tests;
