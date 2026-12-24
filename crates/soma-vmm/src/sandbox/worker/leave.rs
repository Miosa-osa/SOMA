//! Asking the guest of a session its owner ends to write what it holds and leave.

use std::time::Duration;

use soma_guest::{HostControlIo, OperationId, RepairedHostControl};
use soma_kvm::x86_64::{Milestone, SandboxMachine};

use super::super::identity::fresh16;
use super::super::io::HostIo;
use super::super::session::SessionError;
use super::{Ending, own_request};

/// Ends a session whose owner asked for the end or is gone, within the time the guest is given.
pub(super) fn end_session(
    machine: &SandboxMachine,
    repaired: RepairedHostControl<HostIo<'_>>,
    within: Duration,
) -> Result<Ending, SessionError> {
    if machine.guest_end().is_some() {
        return Ok(Ending::ReleasedUnasked);
    }
    let paused = machine
        .is_paused()
        .then_some(|| own_request::resume(machine));
    ask_to_leave(repaired, paused, within)?;
    machine.mark(Milestone::Shutdown);
    Ok(Ending::ShutDown)
}

/// Asks the guest to flush what it holds and leave, running it first with `resume` when it is
/// paused: a guest that does not run writes nothing, and a stop promises its last writes.
fn ask_to_leave<I: HostControlIo>(
    repaired: RepairedHostControl<I>,
    resume: Option<impl FnOnce() -> Result<(), SessionError>>,
    within: Duration,
) -> Result<(), SessionError> {
    if let Some(resume) = resume {
        resume()?;
    }
    let operation = OperationId::new(fresh16()).map_err(|_| SessionError::Execute)?;
    repaired
        .shutdown_within(operation, within)
        .map_err(|_| SessionError::Gone)
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::time::Duration;

    use super::super::suspend::tests::serving_a_shutdown;
    use super::ask_to_leave;

    /// A paused guest was released without a word, and what it had not written was lost.
    #[test]
    fn a_paused_guest_is_run_again_and_asked_to_leave() {
        let (repaired, guest) = serving_a_shutdown();
        let running = Cell::new(false);
        let resume = || {
            running.set(true);
            Ok(())
        };
        ask_to_leave(repaired, Some(resume), Duration::from_mins(1)).expect("acknowledged");
        assert!(running.get());
        guest.join().expect("the guest was asked");
    }
}
