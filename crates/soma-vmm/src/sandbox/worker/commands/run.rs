//! Command admission and buffered/streaming execution helpers for the sandbox worker loop.

use std::sync::Arc;
use std::sync::mpsc::Sender;

use soma_guest::{GuestApi, GuestCommand, OperationId, RepairedHostControl};
use soma_kvm::x86_64::{Milestone, SandboxMachine};

use super::super::super::identity::fresh16;
use super::super::super::io::HostIo;
use super::super::super::session::{Completed, Response, SessionError, Untaken};
use super::super::files;

/// Whether this session may send `command`, answering the owner `ExecuteRefused` when it may not.
pub(super) fn admit<'a>(
    repaired: RepairedHostControl<HostIo<'a>>,
    command: &GuestCommand,
    guest_api: &mut Option<GuestApi>,
    responses: &Sender<Response>,
) -> Result<(RepairedHostControl<HostIo<'a>>, bool), SessionError> {
    let (repaired, admitted) = repaired
        .admits(command, guest_api, || {
            files::nonce_text(&fresh16()).into_bytes()
        })
        .map_err(|_| SessionError::Execute)?;
    if !admitted {
        responses
            .send(Response::ExecuteRefused)
            .map_err(|_| SessionError::Gone)?;
    }
    Ok((repaired, admitted))
}

pub(super) fn run_command<'a>(
    machine: &SandboxMachine,
    repaired: RepairedHostControl<HostIo<'a>>,
    command: GuestCommand,
    responses: &Sender<Response>,
) -> Result<RepairedHostControl<HostIo<'a>>, SessionError> {
    let operation = OperationId::new(fresh16()).map_err(|_| SessionError::Execute)?;
    let (next, outcome) = repaired
        .execute(operation, command)
        .map_err(|_| SessionError::Execute)?;
    machine.mark(Milestone::Execute);
    responses
        .send(Response::Executed(Box::new(Completed {
            status: outcome.status(),
            stdout: outcome.stdout().to_vec(),
            stderr: outcome.stderr().to_vec(),
        })))
        .map_err(|_| SessionError::Gone)?;
    Ok(next)
}

/// Runs one command and leaves its output for the owner as it arrives, then sends the result.
pub(super) fn stream_command<'a>(
    machine: &SandboxMachine,
    repaired: RepairedHostControl<HostIo<'a>>,
    command: GuestCommand,
    responses: &Sender<Response>,
) -> Result<RepairedHostControl<HostIo<'a>>, SessionError> {
    let operation = OperationId::new(fresh16()).map_err(|_| SessionError::Execute)?;
    // A closed response channel cannot abort the guest exchange half way, so the loss is
    // remembered and reported once the exchange has ended cleanly.
    let mut owner_gone = false;
    let untaken = Arc::new(Untaken::default());
    let (repaired, outcome) = repaired
        .execute_streaming(operation, command, |source, bytes| {
            if untaken.push(source, bytes)
                && responses
                    .send(Response::Output(Arc::clone(&untaken)))
                    .is_err()
            {
                owner_gone = true;
            }
        })
        .map_err(|_| SessionError::Execute)?;
    machine.mark(Milestone::Execute);
    if owner_gone {
        return Err(SessionError::Gone);
    }
    responses
        .send(Response::Executed(Box::new(Completed {
            status: outcome.status(),
            stdout: outcome.stdout().to_vec(),
            stderr: outcome.stderr().to_vec(),
        })))
        .map_err(|_| SessionError::Gone)?;
    Ok(repaired)
}
