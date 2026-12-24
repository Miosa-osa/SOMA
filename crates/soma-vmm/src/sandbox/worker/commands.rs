//! Serving bounded commands to the owner of one repaired session.
//!
//! Reaching Ready and answering commands are different jobs: one happens once and decides
//! whether the sandbox exists at all, the other repeats until the owner is done with it. Keeping
//! them apart is what lets the two launch paths share this half without sharing the other.

use std::sync::mpsc::{Receiver, Sender};
use std::time::Duration;

use soma_guest::{FLUSH_BUDGET, GuestApi, GuestCommand, OperationId, RepairedHostControl};
use soma_kvm::head_reads::HeadSpan;
use soma_kvm::x86_64::{Milestone, SandboxMachine};

use super::super::identity::fresh16;
use super::super::io::HostIo;
use super::super::memory;
use super::super::session::{Completed, Request, Response, SessionError};
use super::Ending;
use super::suspend::{self, Step};
use super::wait::{self, Next};
use super::{
    files,
    own_request::{self, OwnRequest},
    pty,
};

/// How long a guest whose owner is gone, or destroys it by force, has to flush and leave.
///
/// Nobody asked for what it holds to be kept, and whoever ended the session waits for the machine,
/// so this is far shorter than the time a stop gives.
const ABANDONED_SHUTDOWN: Duration = Duration::from_secs(5);

/// Announces Ready and serves bounded commands until the owner shuts the sandbox down.
///
/// Reports how the loop ended so only a guest that left on its own is given time to leave.
pub(super) fn serve_commands(
    machine: &SandboxMachine,
    repaired: RepairedHostControl<HostIo<'_>>,
    requests: &Receiver<Request>,
    responses: &Sender<Response>,
    head_reads: &[HeadSpan],
    suspendable: bool,
) -> Result<Ending, SessionError> {
    send_ready(responses, head_reads)?;
    match serve_ready(
        machine,
        repaired,
        requests,
        responses,
        head_reads,
        suspendable,
    ) {
        Ok(Served::Ended(ending)) => Ok(ending),
        Ok(Served::Asked(repaired, within)) => end_session(machine, *repaired, within),
        Err(error) => Ok(Ending::Failed(error)),
    }
}

/// Why the command loop stopped without a failure.
enum Served<'a> {
    Ended(Ending),
    /// The owner asked for the end or is gone, and the guest has this long to answer the shutdown.
    Asked(Box<RepairedHostControl<HostIo<'a>>>, Duration),
}

/// The command loop itself. An error is an operation of a Ready machine that failed.
fn serve_ready<'a>(
    machine: &SandboxMachine,
    mut repaired: RepairedHostControl<HostIo<'a>>,
    requests: &Receiver<Request>,
    responses: &Sender<Response>,
    head_reads: &[HeadSpan],
    suspendable: bool,
) -> Result<Served<'a>, SessionError> {
    // The guest's API level, probed lazily and kept for the session; a command the guest cannot
    // decode is answered `ExecuteRefused` with nothing sent.
    let mut guest_api: Option<GuestApi> = None;
    let mut workspace = super::workspace::Workspace::default();
    let mut own = OwnRequest::new();

    // A closed channel is an ordinary end: the owner dropped the session, as a shutdown would.
    let within = loop {
        let request = match wait::next(|| machine.guest_end(), own.due(), requests) {
            Next::Request(request) => request,
            Next::TooLate(end) => return Ok(Served::Ended(Ending::GuestLeft(end))),
            Next::GuestEnded(end) => return Ok(Served::Ended(Ending::GuestEnded(end))),
            Next::GuestDue => {
                let Ok(next) = own.serve(machine, repaired) else {
                    return Ok(Served::Ended(Ending::Silent));
                };
                repaired = next;
                continue;
            }
            Next::Closed => break ABANDONED_SHUTDOWN,
        };
        if wait::refused_while_paused(own.left_paused(machine.is_paused()), &request) {
            responses
                .send(Response::GuestPaused)
                .map_err(|_| SessionError::Gone)?;
            continue;
        }
        if let Request::Execute(command) | Request::ExecuteStreaming(command) = &request {
            let (next, admitted) = admit(repaired, command, &mut guest_api, responses)?;
            repaired = next;
            if !admitted {
                continue;
            }
        }
        let response = match request {
            // The link is already open by the time commands are served; answering a repeated
            // request keeps the owner's exchange idempotent rather than deadlocking it.
            Request::RaiseLink => {
                machine.set_network_link(true);
                // The ranges travel with both answers, because a launch whose activation is
                // deferred sees only this one.
                Response::Ready {
                    head_reads: head_reads.to_vec(),
                }
            }
            Request::Execute(command) => {
                repaired = run_command(machine, repaired, command, responses)?;
                continue;
            }
            Request::ExecuteStreaming(command) => {
                repaired = stream_command(machine, repaired, command, responses)?;
                continue;
            }
            Request::SetRequestedMemory(bytes) => {
                let outcome = memory::apply(&memory::device_of(machine), bytes);
                Response::Memory(outcome)
            }
            Request::GetMemory => Response::Memory(Ok(memory::level(&memory::device_of(machine)))),
            Request::File(operation) => {
                let (next, answer) =
                    files::perform(repaired, &operation, soma::MAX_FILE_BYTES, &mut guest_api)?;
                repaired = next;
                Response::FileAnswered(Box::new(answer))
            }
            Request::Pty(operation) => {
                let (next, answer) = pty::perform(repaired, &operation)?;
                repaired = next;
                Response::PtyAnswered(Box::new(answer))
            }
            // A machine that is already serving an Instance cannot be assigned another. The
            // pool only ever sends this to a parked sterile worker, so reaching it here means
            // the session is being addressed by something that does not own it.
            Request::Assign(_) => return Err(SessionError::Execute),
            Request::Pause => {
                let stopped = own_request::pause(machine)?;
                own.answer_pause(stopped)
            }
            Request::Resume => {
                own_request::resume(machine)?;
                own.settled_by_owner();
                Response::Resumed
            }
            Request::Workspace(change) => {
                let (next, outcome) =
                    workspace.change(machine, repaired, change, &mut guest_api)?;
                repaired = next;
                Response::Workspace(outcome)
            }
            Request::Checkpoint(job) => workspace.checkpoint(&job, machine),
            Request::Shutdown => break FLUSH_BUDGET,
            Request::Suspend(target) => {
                let admission = if suspendable && !workspace.is_offline() {
                    suspend::admit(machine, &target)
                } else {
                    Err(Response::SuspendRefused)
                };
                match suspend::ask(repaired, admission, &mut guest_api, responses)? {
                    Step::Refused(untouched) => {
                        repaired = *untouched;
                        continue;
                    }
                    Step::Acknowledged(admission) => {
                        return Ok(Served::Ended(Ending::Suspended(target, admission)));
                    }
                }
            }
            // The guest is not told. The session is abandoned with the machine, which the
            // caller finishes without waiting for a guest that was never asked to leave.
            Request::Abort => return Ok(Served::Ended(Ending::Aborted)),
        };
        responses.send(response).map_err(|_| SessionError::Gone)?;
    };
    Ok(Served::Asked(Box::new(repaired), within))
}

fn send_ready(responses: &Sender<Response>, head_reads: &[HeadSpan]) -> Result<(), SessionError> {
    responses
        .send(Response::Ready {
            head_reads: head_reads.to_vec(),
        })
        .map_err(|_| SessionError::Gone)
}

fn end_session(
    machine: &SandboxMachine,
    repaired: RepairedHostControl<HostIo<'_>>,
    within: Duration,
) -> Result<Ending, SessionError> {
    if machine.is_paused() || machine.guest_end().is_some() {
        return Ok(Ending::ReleasedUnasked);
    }
    let operation = OperationId::new(fresh16()).map_err(|_| SessionError::Execute)?;
    repaired
        .shutdown_within(operation, within)
        .map_err(|_| SessionError::Gone)?;
    machine.mark(Milestone::Shutdown);
    Ok(Ending::ShutDown)
}

/// Whether this session may send `command`, answering the owner `ExecuteRefused` when it may not.
///
/// A command whose arguments every guest decodes is admitted without a word. One with an argument
/// longer than a guest below API level 3 decodes is admitted only once the guest answered level 3
/// (ADR 0051, amended); otherwise it is refused with nothing sent and the session is untouched.
fn admit<'a>(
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

fn run_command<'a>(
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

/// Runs one command and hands each output chunk to the owner as it arrives, then the result.
fn stream_command<'a>(
    machine: &SandboxMachine,
    repaired: RepairedHostControl<HostIo<'a>>,
    command: GuestCommand,
    responses: &Sender<Response>,
) -> Result<RepairedHostControl<HostIo<'a>>, SessionError> {
    let operation = OperationId::new(fresh16()).map_err(|_| SessionError::Execute)?;
    // A closed response channel cannot abort the guest exchange half way, so the loss is
    // remembered and reported once the exchange has ended cleanly.
    let mut owner_gone = false;
    let (repaired, outcome) = repaired
        .execute_streaming(operation, command, |source, bytes| {
            if responses
                .send(Response::Output(source, bytes.to_vec()))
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
