//! Driving one command on a hosted machine, buffered or streaming.

use std::{io::BufReader, path::Path, time::Duration};

use soma::{BackendFailureKind, FileCaller, InstanceId};
use soma_vmm::sandbox::ceiling;

use crate::backend::kvm::evidence::CommandParts;

use super::transport::{ask_for, open_for};
use super::{
    Executed, HostFailure, TURN_CEILING, channel,
    wire::{Answer, Call},
};

/// How long a caller waits for its host to answer a command that may take `timeout_ms`, from when
/// the host has taken it.
///
/// A caller that stops waiting leaves an outcome nobody observed, and the machine is released for
/// it. So this wait must outlast every wait inside it: the supervisor's, which exceeds the
/// command's timeout by a minute and the worker's own request to its guest that may be in front,
/// and then the read of a jailed command's output. What the host
/// serves first is not in it, because a command is sent only when its turn has come and one whose
/// turn never comes costs nothing ([`TURN_CEILING`]). A host that died closes the connection and
/// is seen at once, so only one that hangs costs its caller all of this.
pub(in crate::backend::kvm) fn answer_ceiling(timeout_ms: u32) -> Duration {
    Duration::from_millis(u64::from(timeout_ms)) + ceiling::OWN_REQUEST + Duration::from_mins(5)
}

/// Asks the host holding this Instance to run one bounded command, and waits for its end.
///
/// It is not sent when `caller` goes away before the host's turn comes, and so is a streamed one.
pub(in crate::backend::kvm) fn execute(
    directory: &Path,
    instance: &InstanceId,
    parts: CommandParts,
    caller: Option<&FileCaller>,
) -> Result<Executed, HostFailure> {
    let CommandParts {
        program,
        arguments,
        timeout_ms,
        max_output_bytes,
        context,
    } = parts;
    let call = if context.is_empty() {
        Call::Execute {
            instance_id: instance.clone(),
            program,
            arguments,
            timeout_ms,
            max_output_bytes,
        }
    } else {
        Call::ExecuteInContext {
            instance_id: instance.clone(),
            program,
            arguments,
            timeout_ms,
            max_output_bytes,
            context,
        }
    };
    let within = answer_ceiling(timeout_ms);
    match ask_for(caller, directory, instance, &call, TURN_CEILING, within)? {
        Answer::Executed {
            status,
            stdout,
            stderr,
        } => Ok(Executed {
            status,
            stdout,
            stderr,
        }),
        Answer::Refused(refusal) => Err(HostFailure::Refused(refusal.into())),
        _ => Err(HostFailure::Refused(BackendFailureKind::GuestFailure)),
    }
}

/// Runs a command on the hosted machine, delivering each output chunk to `sink` as the host
/// forwards it.
///
/// [`answer_ceiling`] applies to each line, and the time `sink` takes falls between two of them, so
/// neither a silent command nor a slow reader ends the wait while the command may still run. The
/// chunks are checked against the byte counts the final line names; a host that sends more or
/// fewer is not trusted.
pub(in crate::backend::kvm) fn execute_streaming(
    directory: &Path,
    instance: &InstanceId,
    parts: CommandParts,
    caller: Option<&FileCaller>,
    sink: soma::OutputSink<'_>,
) -> Result<Executed, HostFailure> {
    let CommandParts {
        program,
        arguments,
        timeout_ms,
        max_output_bytes,
        context,
    } = parts;
    let call = Call::ExecuteStreaming {
        instance_id: instance.clone(),
        program,
        arguments,
        timeout_ms,
        max_output_bytes,
        context,
    };
    let unavailable = || HostFailure::Refused(BackendFailureKind::Unavailable);
    let within = answer_ceiling(timeout_ms);
    let mut reader = BufReader::new(open_for(
        caller,
        directory,
        instance,
        &call,
        TURN_CEILING,
        within,
    )?);
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    loop {
        match channel::read_line::<Answer>(&mut reader).ok_or_else(unavailable)? {
            Answer::Chunk { channel, bytes } => {
                if (stdout.len() + stderr.len() + bytes.len()) as u64 > max_output_bytes {
                    return Err(HostFailure::Refused(BackendFailureKind::GuestFailure));
                }
                let channel = soma::OutputChannel::from(channel);
                sink(channel, &bytes);
                match channel {
                    soma::OutputChannel::Stdout => stdout.extend_from_slice(&bytes),
                    soma::OutputChannel::Stderr => stderr.extend_from_slice(&bytes),
                }
            }
            Answer::StreamEnded {
                status,
                stdout_bytes,
                stderr_bytes,
            } => {
                if stdout.len() as u64 != stdout_bytes || stderr.len() as u64 != stderr_bytes {
                    return Err(HostFailure::Refused(BackendFailureKind::GuestFailure));
                }
                return Ok(Executed {
                    status,
                    stdout,
                    stderr,
                });
            }
            Answer::Refused(refusal) => return Err(HostFailure::Refused(refusal.into())),
            _ => return Err(HostFailure::Refused(BackendFailureKind::GuestFailure)),
        }
    }
}
