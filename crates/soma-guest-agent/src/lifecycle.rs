//! Authenticated request loop: the repair report, bounded Execute exchanges, and Shutdown.
//!
//! The protocol crate owns the Noise state, framing, accounting, and poisoning; this module
//! only sequences the executor and the typestate controller around it.

use std::time::{Duration, Instant};

use soma_guest::{
    ControlError, ControlFailureClass, ControlIo, GuestCommand, GuestControl, GuestRequest,
    PtyRequest, TerminalStatus,
};

use crate::executor::{self, ExecutorFault, OutputSink, SinkFault};
use crate::filesystem;
use crate::hold;
use crate::pid1;
use crate::pty::Terminal;
use crate::repair::{Controller, Fault, Poisoned, Ready, Suspending};
use crate::shutdown;
use crate::timings::{self, Step};

/// Longest wait for `Prepare`, which the host sends as soon as the session is authenticated.
pub const PREPARE_CEILING: Duration = Duration::from_hours(24);
/// How long a repaired guest waits for its next request: for as long as the machine exists.
///
/// A host that has nothing to ask is not a host that is gone. The process that holds the session
/// also holds the machine, so its end is the machine's, and a session it gives up is closed, which
/// ends the wait at once. Ending the machine here would only destroy a workload nobody disturbed.
pub const REQUEST_WAIT: Duration = Duration::from_hours(24 * 365 * 100);
/// Delivery grace added to a command timeout for its output and terminal report.
///
/// An agent that cannot deliver the report ends its session, and the Instance with it, so this
/// leaves room for a vCPU that is not scheduled for a while. It is less than the host's
/// [`soma_guest::EXECUTE_DELIVERY_GRACE`], so a report the agent still sends is still read.
pub const DELIVERY_GRACE: Duration = Duration::from_secs(5);
/// Budget for the single `RepairComplete` report.
pub const REPORT_BUDGET: Duration = Duration::from_secs(5);
/// Delivery budget for the single outcome that answers a terminal request.
///
/// Like the filesystem budget, it starts once the work is done, so it bounds delivery of one
/// bounded record and not the wait a read carried.
pub const TERMINAL_BUDGET: Duration = Duration::from_secs(5);
/// Delivery budget for the single outcome that answers a filesystem request.
///
/// The budget starts once the operation is done, so it bounds delivery of one bounded record and
/// not the work behind it; a removal of a large tree takes as long as it takes.
pub const OUTCOME_BUDGET: Duration = Duration::from_secs(5);

const AGENT_FAILED_PROCESS_GROUP: i32 = 3;

type SendChunk<I> = fn(GuestControl<I>, Vec<u8>, Instant) -> Result<GuestControl<I>, ControlError>;

struct ControlSink<I: ControlIo> {
    control: Option<GuestControl<I>>,
    deadline: Instant,
}

impl<I: ControlIo> ControlSink<I> {
    /// Copies one already admitted chunk into the record the protocol crate owns.
    ///
    /// The copy is bounded by the executor's fixed chunk size and is released as soon as the
    /// record is sealed, so no queue forms behind a slow or hostile peer.
    fn send(&mut self, bytes: &[u8], send: SendChunk<I>) -> Result<(), SinkFault> {
        let control = self.control.take().ok_or(SinkFault)?;
        match send(control, bytes.to_vec(), self.deadline) {
            Ok(control) => {
                self.control = Some(control);
                Ok(())
            }
            Err(_) => Err(SinkFault),
        }
    }
}

impl<I: ControlIo> OutputSink for ControlSink<I> {
    fn stdout(&mut self, bytes: &[u8]) -> Result<(), SinkFault> {
        self.send(bytes, GuestControl::stdout)
    }

    fn stderr(&mut self, bytes: &[u8]) -> Result<(), SinkFault> {
        self.send(bytes, GuestControl::stderr)
    }
}

fn run_command<I: ControlIo>(
    control: GuestControl<I>,
    command: &GuestCommand,
) -> Result<(GuestControl<I>, TerminalStatus), Fault> {
    let deadline = Instant::now()
        + Duration::from_millis(u64::from(command.timeout_millis()))
        + DELIVERY_GRACE;
    let mut sink = ControlSink {
        control: Some(control),
        deadline,
    };
    let completion = executor::execute(command, &mut sink);
    let control = sink.control.ok_or(Fault::Control)?;
    let status = match completion {
        Ok(completion) => completion.status,
        Err(ExecutorFault::Sink) => return Err(Fault::Control),
        // Decided before the spawn, so the host may take it for a command that never started.
        Err(ExecutorFault::Invocation(_)) => {
            TerminalStatus::AgentFailed(TerminalStatus::AGENT_REFUSED_INVOCATION)
        }
        Err(ExecutorFault::ProcessGroup) => TerminalStatus::AgentFailed(AGENT_FAILED_PROCESS_GROUP),
    };
    let control = timings::measure(Step::TerminalReport, || control.terminal(status, deadline))
        .map_err(|_| Fault::Control)?;
    Ok((control, status))
}

/// Receives `Prepare` and reports repair complete under the authenticated session.
///
/// Nothing is executed here. The report is the readiness evidence: it is authenticated with
/// this Instance's own session key, so it already proves the guest that answers is the guest
/// this launch repaired, and running a command to say so again only costs a process.
///
/// # Errors
///
/// Returns the fault that must poison the guest.
pub fn prepare<I: ControlIo>(control: GuestControl<I>) -> Result<GuestControl<I>, Fault> {
    prepare_before(control, Instant::now() + PREPARE_CEILING)
}

pub(crate) fn prepare_before<I: ControlIo>(
    control: GuestControl<I>,
    deadline: Instant,
) -> Result<GuestControl<I>, Fault> {
    let (control, request) = timings::measure(Step::RequestWait, || control.next_request(deadline))
        .map_err(|_| Fault::Control)?;
    if !matches!(request, GuestRequest::Prepare { .. }) {
        return Err(Fault::Control);
    }
    timings::measure(Step::RepairReport, || {
        control.repair_complete(Instant::now() + REPORT_BUDGET)
    })
    .map_err(|_| Fault::Control)
}

/// How a served session ended, when it did not power the machine off.
pub enum Served {
    /// A fault poisoned the guest.
    Poisoned(Controller<Poisoned>),
    /// The host suspended the Instance: the session is retired and acknowledged, and the caller
    /// parks the guest at the suspension point. Every process is kept except those of an open
    /// terminal that end with it, its shell and the program in its foreground.
    Suspended(Controller<Suspending>),
}

impl From<Controller<Poisoned>> for Served {
    fn from(poisoned: Controller<Poisoned>) -> Self {
        Self::Poisoned(poisoned)
    }
}

/// Serves authenticated requests until shutdown powers the machine off, a suspension retires the
/// session, or a fault poisons it.
///
/// `quiesce` runs when a Suspend arrives and before it is acknowledged: the acknowledgement is
/// the host's signal that the guest is ready to be read, so the link is already down and the
/// overlay already flushed when it is sent.
pub fn serve<I: ControlIo>(
    controller: Controller<Ready>,
    control: GuestControl<I>,
    mut reconnect: impl FnMut() -> Result<GuestControl<I>, Fault>,
    quiesce: impl FnOnce() -> Result<(), Fault>,
    workspace: &mut crate::boot::Workspace,
) -> Served {
    let mut quiesce = Some(quiesce);
    let mut controller = controller;
    let mut control = control;
    // The one terminal outlives every request, because a session a caller opened has to still
    // be there when the caller's next request arrives. It is created here rather than lazily so
    // that the loop owns it for exactly as long as it owns the session.
    let mut terminal = Terminal::new();
    // Whoever held the terminal is gone with the session, so it is ended as a close would, jobs too.
    let mut succeed = |terminal: &mut Terminal| {
        let connected = reconnect()?;
        let _ = terminal.perform(&PtyRequest::Close);
        Ok(connected)
    };
    loop {
        // The wait below reaps while it is idle; this covers a caller whose requests arrive
        // faster than that wait ever times out. A request that itself waits, a command or a
        // terminal read, reaps inside its own wait, since this runs only once per request.
        pid1::reap_due();
        let (next, request) = match control.next_request(Instant::now() + REQUEST_WAIT) {
            Ok(request) => request,
            Err(error) if error.class() == ControlFailureClass::Io => {
                match succeed(&mut terminal) {
                    Ok(connected) => {
                        control = connected;
                        continue;
                    }
                    Err(fault) => return controller.poison(fault).into(),
                }
            }
            Err(_) => return controller.poison(Fault::Control).into(),
        };
        match request {
            GuestRequest::Execute { command, .. } => {
                let running = match controller.run(Ok(())) {
                    Ok((running, ())) => running,
                    Err(poisoned) => return poisoned.into(),
                };
                match run_command(next, &command) {
                    Ok((after, _)) => {
                        control = after;
                        controller = match running.finish(Ok(())) {
                            Ok((ready, ())) => ready,
                            Err(poisoned) => return poisoned.into(),
                        };
                    }
                    Err(fault) => return running.poison(fault).into(),
                }
            }
            GuestRequest::File { request, .. } => {
                // A filesystem request is not a command, so it takes no lifecycle transition:
                // the controller counts commands, and counting these among them would make the
                // ledger describe work that never ran a process.
                let outcome = filesystem::perform(&request);
                match next.file_outcome(&outcome, Instant::now() + OUTCOME_BUDGET) {
                    Ok(after) => control = after,
                    Err(_) => return controller.poison(Fault::Control).into(),
                }
            }
            GuestRequest::Workspace { action, .. } => {
                let outcome = workspace.perform(action);
                match next.workspace_outcome(outcome, Instant::now() + OUTCOME_BUDGET) {
                    Ok(after) => control = after,
                    Err(_) => return controller.poison(Fault::Control).into(),
                }
            }
            GuestRequest::Hold { request, .. } => {
                let outcome = hold::perform(request);
                let answered = match next.hold_outcome(outcome, Instant::now() + OUTCOME_BUDGET) {
                    // This may be a copy captured meanwhile, whose session ended with the capture.
                    Err(error) if error.class() == ControlFailureClass::Io => {
                        succeed(&mut terminal)
                    }
                    answered => answered.map_err(|_| Fault::Control),
                };
                match answered {
                    Ok(after) => control = after,
                    Err(fault) => return controller.poison(fault).into(),
                }
            }
            GuestRequest::Pty { request, .. } => {
                // A terminal request is not a command either, so it takes no lifecycle
                // transition, for the same reason a filesystem request takes none.
                let outcome = terminal.perform(&request);
                match next.pty_outcome(&outcome, Instant::now() + TERMINAL_BUDGET) {
                    Ok(after) => control = after,
                    Err(_) => return controller.poison(Fault::Control).into(),
                }
            }
            GuestRequest::Shutdown { .. } => match controller.stop(Ok(())) {
                Ok((_stopping, ())) => shutdown::perform(next),
                Err(poisoned) => return poisoned.into(),
            },
            // The acknowledgement consumes the session, so the Noise state is gone before the
            // agent parks; an acknowledgement that cannot be sent poisons rather than parks.
            GuestRequest::Suspend { .. } => {
                let quiesced = quiesce
                    .take()
                    .map_or(Err(Fault::Order), |quiesce| quiesce());
                let acknowledged = quiesced.and_then(|()| {
                    next.suspend_ack(Instant::now() + TERMINAL_BUDGET)
                        .map_err(|_| Fault::Control)
                });
                return match controller.suspend(acknowledged) {
                    Ok((suspending, ())) => Served::Suspended(suspending),
                    Err(poisoned) => Served::Poisoned(poisoned),
                };
            }
            GuestRequest::Prepare { .. } => return controller.poison(Fault::Control).into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_guest_nobody_asks_anything_outlives_every_host() {
        assert!(REQUEST_WAIT > Duration::from_hours(24 * 365 * 10));
        assert!(Instant::now().checked_add(REQUEST_WAIT).is_some());
    }

    #[test]
    fn budgets_are_failure_ceilings_not_latency_targets() {
        assert_eq!(PREPARE_CEILING, Duration::from_hours(24));
        assert_eq!(DELIVERY_GRACE, Duration::from_secs(5));
        assert!(DELIVERY_GRACE < soma_guest::EXECUTE_DELIVERY_GRACE);
        assert!(REPORT_BUDGET <= Duration::from_secs(5));
        assert!(OUTCOME_BUDGET <= Duration::from_secs(5));
        assert!(TERMINAL_BUDGET <= Duration::from_secs(5));
    }
}
