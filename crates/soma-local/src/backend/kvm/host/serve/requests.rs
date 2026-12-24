//! One call at a time: reading it, answering it, and the release that ends the host.

use std::{io::BufReader, os::unix::net::UnixStream};

use soma::{BackendFailureKind, InstanceId};
use soma_guest::GuestCommand;

use crate::backend::kvm::{KvmBackend, lifecycle::Force};

use super::super::{
    channel,
    wire::{Answer, Call},
};
use super::REQUEST_CEILING;

pub(super) fn receive(stream: &mut UnixStream) -> Option<Call> {
    stream.set_read_timeout(Some(REQUEST_CEILING)).ok()?;
    let mut reader = BufReader::new(stream.try_clone().ok()?);
    channel::read_line::<Call>(&mut reader)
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
    let answer = stream_command(backend, stream, &instance_id, command, &context);
    let _ignored = channel::write_line(stream, &answer);
}

/// Runs one streaming command, writing each chunk to the caller's connection as it arrives, and
/// returns the one final answer.
///
/// A caller that stops reading cannot abort the guest exchange half way, so the failed write is
/// remembered, further chunks are dropped, and the command still ends and is recorded.
fn stream_command(
    backend: &mut KvmBackend,
    stream: &mut UnixStream,
    instance_id: &InstanceId,
    (program, arguments, timeout_ms, max_output_bytes): (Vec<u8>, Vec<Vec<u8>>, u32, u64),
    context: &crate::backend::kvm::evidence::WireContext,
) -> Answer {
    let Ok(command) = GuestCommand::new(program, arguments, timeout_ms, max_output_bytes)
        .and_then(|command| context.clone().apply(command))
    else {
        return Answer::Refused(BackendFailureKind::WorkloadRejected.into());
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
        }
    };
    match backend.execute_resident_streaming(instance_id, command, &mut sink) {
        Ok((status, stdout, stderr)) => Answer::StreamEnded {
            status,
            stdout_bytes: stdout.len() as u64,
            stderr_bytes: stderr.len() as u64,
        },
        Err(kind) => Answer::Refused(kind.into()),
    }
}
