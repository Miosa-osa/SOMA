//! Holding the workload still around a capture, for a guest that may be slow or hostile.
//!
//! The capture waits [`CAPTURE_PATIENCE`] for an answer and then goes on without it, and the
//! source is told to let go the moment it runs again. What the guest still owes is read after
//! the owner has the checkpoint, so a guest that says nothing delays neither, and one that is
//! only slow keeps its machine.

use std::collections::VecDeque;
use std::mem;
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

use soma::{CheckpointFlush, CheckpointGuest, CheckpointPrograms};
use soma_guest::{
    ControlError, FlushOutcome, GuestApi, HoldOutcome, HoldRequest, HostControlIo, Owed,
    OwedAnswer, ProgramHold, RepairedHostControl,
};
use soma_kvm::x86_64::SandboxMachine;

use super::super::{
    CheckpointJob, CheckpointJobError, SessionError,
    ceiling::{CAPTURE_PATIENCE, OWN_EXCHANGE},
    identity::fresh16,
    session::Response,
};
use super::files::nonce_text;

/// A session whose guest may still owe answers, which come in the order they were asked for.
struct Unsettled<I: HostControlIo> {
    control: RepairedHostControl<I>,
    owed: VecDeque<Owed>,
}

type Session<I> = Result<Unsettled<I>, SessionError>;

/// Captures the running machine and answers its owner, then reads what the guest still owes.
///
/// `None` is a session that ended with or after the capture, whose owner has its answer.
///
/// # Errors
///
/// The session ended before the machine was captured, or nobody is there to be answered.
pub(super) fn serve<I: HostControlIo>(
    machine: &SandboxMachine,
    (control, api): (RepairedHostControl<I>, &mut Option<GuestApi>),
    job: &CheckpointJob,
    (workspace_offline, extra_attached): (bool, bool),
    responses: &Sender<Response>,
) -> Result<Option<RepairedHostControl<I>>, SessionError> {
    let answer = |captured| {
        let answer = Response::Checkpointed(captured);
        responses.send(answer).map_err(|_| SessionError::Gone)
    };
    if machine.any_extra_volume_attached() || extra_attached {
        answer(Err(CheckpointJobError::ExtraVolumesAttached))?;
        return Ok(Some(control));
    }
    if workspace_offline {
        answer(Err(CheckpointJobError::CaptureRefused))?;
        return Ok(Some(control));
    }
    let capture = |resumed: &mut dyn FnMut()| job.capture(machine, resumed);
    let (session, captured, guest) =
        around(control, api, job.flush_millis, CAPTURE_PATIENCE, capture)?;
    answer(captured.map(|manifest| Box::new((manifest, guest))))?;
    Ok(session.and_then(|session| session.settle(api)).ok())
}

type Around<I, T> = (Session<I>, Result<T, CheckpointJobError>, CheckpointGuest);

/// Runs `capture`, which calls what it is given as soon as the source runs again, with the
/// workload held if the guest can do that and says so in time.
fn around<I: HostControlIo, T>(
    control: RepairedHostControl<I>,
    api: &mut Option<GuestApi>,
    flush_millis: Option<u32>,
    patience: Duration,
    capture: impl FnOnce(&mut dyn FnMut()) -> Result<T, CheckpointJobError>,
) -> Result<Around<I, T>, SessionError> {
    let asked = Instant::now();
    let owed = VecDeque::new();
    let (session, mut guest, mut holding) =
        Unsettled { control, owed }.hold(api, flush_millis, patience)?;
    let mut session = Ok(session);
    let mut release = || {
        if mem::take(&mut holding) {
            let held = mem::replace(&mut session, Err(SessionError::Gone));
            session = held.and_then(Unsettled::release);
        }
    };
    let captured = capture(&mut release);
    if matches!(captured, Err(CheckpointJobError::SourceUnconfirmed)) {
        // The machine may be standing still, and its owner gives it up on this answer.
        if let Ok(session) = &mut session {
            session.owed.clear();
        }
        return Ok((session, captured, guest));
    }
    // Refused before the machine was paused, it has been running all along.
    release();
    while let Ok(waiting) = session {
        let (waiting, answer) = match waiting.answer(patience, patience) {
            Ok(answered) => answered,
            Err(ended) => {
                session = Err(ended);
                break;
            }
        };
        session = Ok(waiting);
        match answer {
            None => break,
            Some(OwedAnswer::Api(level)) => *api = Some(level),
            Some(OwedAnswer::Hold(HoldOutcome::Released { held_millis })) if held_millis > 0 => {
                // The guest may say anything, but not longer than all of this took.
                let all = u32::try_from(asked.elapsed().as_millis()).unwrap_or(u32::MAX);
                guest.stopped_ms = Some(held_millis.min(all));
            }
            // A hold that came too late to say anything about what was captured.
            Some(OwedAnswer::Hold(_)) => {}
        }
    }
    Ok((session, captured, guest))
}

impl<I: HostControlIo> Unsettled<I> {
    /// Asks the guest to hold its workload, and says what came of it and whether to release it.
    fn hold(
        mut self,
        api: &mut Option<GuestApi>,
        flush_millis: Option<u32>,
        patience: Duration,
    ) -> Result<(Self, CheckpointGuest, bool), SessionError> {
        let note = |programs, flush| CheckpointGuest {
            programs,
            stopped_ms: None,
            flush: flush_millis.map_or(CheckpointFlush::NotRequested, |_| flush),
        };
        let silent = note(CheckpointPrograms::NoAnswer, CheckpointFlush::NoAnswer);
        if api.is_none() {
            let nonce = nonce_text(&fresh16());
            self = self.ask(|control| control.ask_guest_api(nonce.as_bytes()))?;
            let answer;
            (self, answer) = self.answer(patience, patience)?;
            let Some(OwedAnswer::Api(level)) = answer else {
                return Ok((self, silent, false));
            };
            *api = Some(level);
        }
        if !api.is_some_and(GuestApi::has_program_hold) {
            let old = note(
                CheckpointPrograms::Unsupported,
                CheckpointFlush::Unsupported,
            );
            return Ok((self, old, false));
        }
        self = self.ask(|control| control.ask_hold(HoldRequest::Hold { flush_millis }))?;
        let work = Duration::from_millis(u64::from(flush_millis.unwrap_or(0)));
        let (session, answer) = self.answer(patience + work, patience)?;
        let Some(OwedAnswer::Hold(HoldOutcome::Hold { programs, flush })) = answer else {
            // It may hold them yet, so it is told to let go like one that answered.
            return Ok((session, silent, true));
        };
        let programs = match programs {
            ProgramHold::Held => CheckpointPrograms::Frozen,
            ProgramHold::Incomplete => CheckpointPrograms::Incomplete,
            ProgramHold::Unsupported => CheckpointPrograms::Unsupported,
        };
        let flush = match flush {
            FlushOutcome::Written => CheckpointFlush::Written,
            FlushOutcome::TimedOut => CheckpointFlush::TimedOut,
            // An answer to a question that was asked has no other word for this.
            FlushOutcome::Failed | FlushOutcome::NotRequested => CheckpointFlush::Failed,
        };
        let holding = programs != CheckpointPrograms::Unsupported;
        Ok((session, note(programs, flush), holding))
    }

    fn release(self) -> Session<I> {
        self.ask(|control| control.ask_hold(HoldRequest::Release))
    }

    fn ask(
        self,
        ask: impl FnOnce(RepairedHostControl<I>) -> Result<(RepairedHostControl<I>, Owed), ControlError>,
    ) -> Session<I> {
        let Self { control, mut owed } = self;
        let (control, next) = ask(control).map_err(|_| SessionError::Gone)?;
        owed.push_back(next);
        Ok(Self { control, owed })
    }

    /// The next answer the guest owes, or `None` when none is owed or it does not begin to come
    /// within `patience`. One that has begun must arrive within `whole`.
    fn answer(
        self,
        patience: Duration,
        whole: Duration,
    ) -> Result<(Self, Option<OwedAnswer>), SessionError> {
        let Self { control, mut owed } = self;
        let Some(next) = owed.pop_front() else {
            return Ok((Self { control, owed }, None));
        };
        let (control, begun) = control
            .answers_within(patience)
            .map_err(|_| SessionError::Gone)?;
        if !begun {
            owed.push_front(next);
            return Ok((Self { control, owed }, None));
        }
        let (control, answer) = control
            .owed_answer(next, whole)
            .map_err(|_| SessionError::Gone)?;
        Ok((Self { control, owed }, Some(answer)))
    }

    /// Reads whatever the guest still owes, all of it within [`OWN_EXCHANGE`], so that the session
    /// can carry the next request.
    ///
    /// # Errors
    ///
    /// The guest was silent for that long, or its session ended.
    fn settle(self, api: &mut Option<GuestApi>) -> Result<RepairedHostControl<I>, SessionError> {
        let Self { mut control, owed } = self;
        let until = Instant::now() + OWN_EXCHANGE;
        for owed in owed {
            let left = until.saturating_duration_since(Instant::now());
            let answer;
            (control, answer) = control
                .owed_answer(owed, left)
                .map_err(|_| SessionError::Gone)?;
            if let OwedAnswer::Api(level) = answer {
                *api = Some(level);
            }
        }
        Ok(control)
    }
}

#[cfg(test)]
mod tests;
