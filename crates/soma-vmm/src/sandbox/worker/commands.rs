//! Serving bounded commands to the owner of one repaired session.
//!
//! Reaching Ready and answering commands are different jobs: one happens once and decides
//! whether the sandbox exists at all, the other repeats until the owner is done with it. Keeping
//! them apart is what lets the two launch paths share this half without sharing the other.

use std::sync::mpsc::{Receiver, Sender};
use std::time::Duration;

use soma_guest::{GuestApi, RepairedHostControl};
use soma_kvm::head_reads::HeadSpan;
use soma_kvm::x86_64::SandboxMachine;

use super::super::io::HostIo;
use super::super::memory;
use super::super::session::{Request, Response, SessionError};
use super::Ending;
use super::suspend::{self, Step};
use super::wait::{self, Next};
use super::{
    checkpoint, extra_volume, files, leave,
    own_request::{self, OwnRequest},
    pty, workspace,
};

mod run;

use run::{admit, run_command, stream_command};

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
        Ok(Served::Asked(repaired, within)) => leave::end_session(machine, *repaired, within),
        Err(error) => Ok(Ending::Failed(error)),
    }
}

/// Why the command loop stopped without a failure.
enum Served<'a> {
    Ended(Ending),
    /// The owner asked for the end or is gone, and the guest has this long to answer the shutdown.
    Asked(Box<RepairedHostControl<HostIo<'a>>>, Duration),
}

enum Dispatch<'a> {
    Continue(Box<RepairedHostControl<HostIo<'a>>>),
    Ended(Ending),
}

struct LoopState {
    guest_api: Option<GuestApi>,
    workspace: workspace::Workspace,
    extra_volumes: extra_volume::ExtraVolumes,
    own: OwnRequest,
    suspendable: bool,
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
    let mut state = LoopState {
        guest_api: None,
        workspace: workspace::Workspace::default(),
        extra_volumes: extra_volume::ExtraVolumes::default(),
        own: OwnRequest::new(),
        suspendable,
    };

    let within = loop {
        let request = match wait::next(|| machine.guest_end(), state.own.due(), requests) {
            Next::Request(request) => request,
            Next::TooLate(end) => return Ok(Served::Ended(Ending::GuestLeft(end))),
            Next::GuestEnded(end) => return Ok(Served::Ended(Ending::GuestEnded(end))),
            Next::GuestDue => {
                let Ok(next) = state.own.serve(machine, repaired) else {
                    return Ok(Served::Ended(Ending::Silent));
                };
                repaired = next;
                continue;
            }
            Next::Shutdown(within) => break within,
        };
        if wait::refused_while_paused(state.own.left_paused(machine.is_paused()), &request) {
            responses
                .send(Response::GuestPaused)
                .map_err(|_| SessionError::Gone)?;
            continue;
        }
        if let Request::Execute(command) | Request::ExecuteStreaming(command) = &request {
            let (next, admitted) = admit(repaired, command, &mut state.guest_api, responses)?;
            repaired = next;
            if !admitted {
                continue;
            }
        }
        match dispatch(
            machine, repaired, request, &mut state, head_reads, responses,
        )? {
            Dispatch::Continue(next) => repaired = *next,
            Dispatch::Ended(ending) => return Ok(Served::Ended(ending)),
        }
    };
    Ok(Served::Asked(Box::new(repaired), within))
}

fn dispatch<'a>(
    machine: &SandboxMachine,
    mut repaired: RepairedHostControl<HostIo<'a>>,
    request: Request,
    state: &mut LoopState,
    head_reads: &[HeadSpan],
    responses: &Sender<Response>,
) -> Result<Dispatch<'a>, SessionError> {
    let response = match request {
        Request::RaiseLink => {
            machine.set_network_link(true);
            Response::Ready {
                head_reads: head_reads.to_vec(),
            }
        }
        Request::Execute(command) => {
            let next = run_command(machine, repaired, command, responses)?;
            return Ok(Dispatch::Continue(Box::new(next)));
        }
        Request::ExecuteStreaming(command) => {
            let next = stream_command(machine, repaired, command, responses)?;
            return Ok(Dispatch::Continue(Box::new(next)));
        }
        Request::SetRequestedMemory(bytes) => {
            Response::Memory(memory::apply(&memory::device_of(machine), bytes))
        }
        Request::GetMemory => Response::Memory(Ok(memory::level(&memory::device_of(machine)))),
        Request::File(operation) => {
            let answer;
            (repaired, answer) = files::perform(
                repaired,
                &operation,
                soma::MAX_FILE_BYTES,
                &mut state.guest_api,
            )?;
            Response::FileAnswered(Box::new(answer))
        }
        Request::Pty(operation) => {
            let answer;
            (repaired, answer) = pty::perform(repaired, &operation)?;
            Response::PtyAnswered(Box::new(answer))
        }
        Request::Assign(_) | Request::Shutdown(_) => return Err(SessionError::Execute),
        Request::Pause => state.own.answer_pause(own_request::pause(machine)?),
        Request::Resume => {
            own_request::resume(machine)?;
            state.own.settled_by_owner();
            Response::Resumed
        }
        Request::Workspace(change) => {
            let outcome;
            (repaired, outcome) =
                state
                    .workspace
                    .change(machine, repaired, change, &mut state.guest_api)?;
            Response::Workspace(outcome)
        }
        Request::ExtraVolume(change) => {
            let status;
            (repaired, status) =
                state
                    .extra_volumes
                    .change(machine, repaired, change, &mut state.guest_api)?;
            Response::ExtraVolume(status)
        }
        Request::Checkpoint(job) => {
            let guards = (
                state.workspace.is_offline(),
                state.extra_volumes.any_attached(),
            );
            let session = (repaired, &mut state.guest_api);
            return match checkpoint::serve(machine, session, &job, guards, responses)? {
                Some(next) => Ok(Dispatch::Continue(Box::new(next))),
                None => Ok(Dispatch::Ended(Ending::Silent)),
            };
        }
        Request::Suspend(target) => {
            let may = state.suspendable && !state.workspace.is_offline();
            let extra = state.extra_volumes.any_attached();
            let session = (repaired, &mut state.guest_api);
            return match suspend::serve(may, extra, machine, &target, session, responses)? {
                Step::Refused(untouched) => Ok(Dispatch::Continue(untouched)),
                Step::Acknowledged(admission) => {
                    Ok(Dispatch::Ended(Ending::Suspended(target, admission)))
                }
            };
        }
        Request::Abort => return Ok(Dispatch::Ended(Ending::Aborted)),
    };
    responses.send(response).map_err(|_| SessionError::Gone)?;
    Ok(Dispatch::Continue(Box::new(repaired)))
}

fn send_ready(responses: &Sender<Response>, head_reads: &[HeadSpan]) -> Result<(), SessionError> {
    responses
        .send(Response::Ready {
            head_reads: head_reads.to_vec(),
        })
        .map_err(|_| SessionError::Gone)
}
