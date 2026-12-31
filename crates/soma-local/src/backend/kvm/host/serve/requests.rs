//! One call at a time: reading it, answering it, and the release that ends the host.

use std::{net::Shutdown, os::unix::net::UnixStream, time::Instant};

use soma::{BackendFailureKind, InstanceId};
use soma_guest::GuestCommand;

use crate::backend::kvm::{KvmBackend, lifecycle::Force};

use super::super::{
    channel,
    wire::{Answer, Call, MAX_LINE_BYTES},
};
use super::REQUEST_CEILING;

/// Hears the request of a caller that has connected.
pub(super) fn receive(stream: &UnixStream) -> Option<Call> {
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
        } => workspace_change(backend, &instance_id, &request),
        Call::ExtraVolumeAttach {
            instance_id,
            request,
        } => extra_volume_attach(backend, &instance_id, &request),
        Call::ExtraVolumeDetach {
            instance_id,
            request,
        } => extra_volume_detach(backend, &instance_id, &request),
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
            flush_millis,
        } => match backend.checkpoint_resident(&instance_id, &operation_id, flush_millis) {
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
            automatic: _,
        } => match backend.resize_resident(&instance_id, request) {
            Ok(outcome) => Answer::Resized(outcome),
            Err(failure) => Answer::ResizeRefused(failure),
        },
        Call::Suspend {
            instance_id,
            staging,
            knows_no_room,
        } => suspended(
            backend.suspend_resident(&instance_id, &staging),
            knows_no_room,
        ),
        // An egress change is answered by the loop too, in the turn of the host's window watch.
        Call::Cleanup { .. }
        | Call::SetEgress { .. }
        | Call::Shutdown
        | Call::WorkerEnded
        | Call::Tunnel { .. }
        | Call::FileStream { .. }
        | Call::ExecuteStreaming { .. } => Answer::Refused(BackendFailureKind::Unsupported.into()),
    }
}

fn workspace_change(backend: &mut KvmBackend, instance: &InstanceId, bytes: &[u8]) -> Answer {
    let result = soma_hostd::Request::decode(bytes)
        .map_err(|_| BackendFailureKind::WorkloadRejected)
        .and_then(|request| backend.change_resident_workspace(instance, request));
    match result {
        Ok(reply) => Answer::WorkspaceVolume(reply.encode()),
        Err(kind) => Answer::Refused(kind.into()),
    }
}

fn extra_volume_attach(backend: &mut KvmBackend, instance: &InstanceId, bytes: &[u8]) -> Answer {
    match soma_hostd::Request::decode(bytes) {
        Ok(soma_hostd::Request::DataVolumeStage(frame)) => {
            match backend.attach_resident_extra_volume(instance, &frame) {
                Ok(outcome) => Answer::ExtraVolume(outcome),
                Err(failure) => Answer::ExtraVolumeRefused(failure),
            }
        }
        _ => Answer::ExtraVolumeRefused(crate::ExtraVolumeFailure::InvalidRequest),
    }
}

fn extra_volume_detach(backend: &mut KvmBackend, instance: &InstanceId, bytes: &[u8]) -> Answer {
    match soma_hostd::Request::decode(bytes) {
        Ok(soma_hostd::Request::DataVolumeDetach(frame)) => {
            match backend.detach_resident_extra_volume(instance, &frame) {
                Ok(outcome) => Answer::ExtraVolume(outcome),
                Err(failure) => Answer::ExtraVolumeRefused(failure),
            }
        }
        _ => Answer::ExtraVolumeRefused(crate::ExtraVolumeFailure::InvalidRequest),
    }
}

/// What became of a suspension, in words its caller knows.
fn suspended(outcome: Result<bool, BackendFailureKind>, knows_no_room: bool) -> Answer {
    match outcome {
        Ok(true) => Answer::Suspended,
        Ok(false) => Answer::SuspendRefused,
        // Its machine runs on, and a caller that does not know that would end it.
        Err(BackendFailureKind::CapacityExhausted) if !knows_no_room => Answer::SuspendRefused,
        Err(kind) => Answer::Refused(kind.into()),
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
        let _ignored = channel::answer(stream, &answer);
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
    // One for the whole stream: a caller that took every line just in time would otherwise hold
    // the loop for as long again for each line already on its way.
    let mut left = channel::ANSWER_STALL;
    let mut sink = |channel: soma::OutputChannel, bytes: &[u8]| {
        if caller_gone {
            return;
        }
        let chunk = Answer::Chunk {
            channel: channel.into(),
            bytes: bytes.to_vec(),
        };
        let began = Instant::now();
        let taken = channel::answer_within(stream, &chunk, left);
        left = left.saturating_sub(began.elapsed());
        if taken.is_err() {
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
mod suspended_tests;
#[cfg(test)]
mod unread_tests;
