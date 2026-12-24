use super::{
    Machine, State,
    fault::{
        instance_mismatch, lifecycle_failure, operation_capacity_exceeded, operation_conflict,
    },
};
use crate::{
    CleanupEvidence, Execute, Executed, ExitStatus, Failure, FailureKind, FailurePhase, Milestones,
    control::{OutputStream, OutputWindow},
    platform::PlatformExecution,
};

impl Machine {
    /// Executes one bounded command through the repaired authenticated guest channel.
    ///
    /// # Errors
    ///
    /// Returns a typed [`Failure`] when the Instance is not Ready, identity does not match, the
    /// operation conflicts, or authenticated execution fails.
    pub fn execute(&mut self, request: Execute) -> Result<Executed, Failure> {
        self.execute_streaming(request, &mut |_, _| {})
    }

    /// Executes one command like [`Self::execute`], and reports each output chunk to `sink` as
    /// the platform produces it.
    ///
    /// A request that replays a retained receipt runs nothing, so it reports no chunks; the
    /// caller reads the retained output by window, exactly as it would after `execute`.
    ///
    /// # Errors
    ///
    /// Returns the typed [`Failure`] `execute` does.
    pub fn execute_streaming(
        &mut self,
        request: Execute,
        sink: &mut dyn FnMut(OutputStream, &[u8]),
    ) -> Result<Executed, Failure> {
        match self.operations.replay_execute(&request) {
            Ok(Some(outcome)) => return outcome,
            Err(_) => return Err(operation_conflict()),
            Ok(None) => {}
        }
        self.validate_execute(&request)?;
        self.operations
            .ensure_execute_capacity(&request)
            .map_err(|_| operation_capacity_exceeded())?;

        let outcome = self.perform_execute(&request, sink);
        self.operations.record_execute(request, outcome.clone());
        outcome
    }

    /// One bounded window of a completed Execute's output, or `None` when that operation
    /// produced no retained receipt.
    ///
    /// The bytes come out of the receipt the Execute already returned rather than from the
    /// guest, so a supervisor that reads a window twice reads the same bytes and a window can
    /// never observe a command that has since run again.
    #[must_use]
    pub fn output(&self, window: &OutputWindow) -> Option<&[u8]> {
        let executed = self.operations.executed(window.operation_id())?;
        let bytes = match window.stream() {
            OutputStream::Stdout => executed.stdout(),
            OutputStream::Stderr => executed.stderr(),
        };
        let (start, end) = window.range(bytes.len());
        bytes.get(start..end)
    }

    fn perform_execute(
        &mut self,
        request: &Execute,
        sink: &mut dyn FnMut(OutputStream, &[u8]),
    ) -> Result<Executed, Failure> {
        let guest = self.guest.as_mut().ok_or_else(lifecycle_failure)?;
        let outcome = match self.platform.execute_streaming(request, guest, sink) {
            Ok(outcome) => outcome,
            Err(failure) => {
                // Only a command that certainly started nothing leaves the machine serving.
                let refusal = failure.refusal();
                if refusal.is_none() {
                    self.lose();
                }
                return Err(Failure::new(
                    refusal.unwrap_or(FailureKind::ExecuteFailed),
                    FailurePhase::Execute,
                    failure.recovery(),
                    Milestones::default(),
                    CleanupEvidence::NotRequired,
                ));
            }
        };

        let (status, stdout, stderr) = bounded_output(outcome, request);
        Ok(Executed::new(
            request.operation_id(),
            request.instance_id(),
            status,
            stdout,
            stderr,
        ))
    }

    fn validate_execute(&self, request: &Execute) -> Result<(), Failure> {
        if self.state != State::Ready {
            return Err(lifecycle_failure());
        }
        if self.instance_id != Some(request.instance_id()) {
            return Err(instance_mismatch());
        }
        Ok(())
    }
}

fn bounded_output(outcome: PlatformExecution, request: &Execute) -> (ExitStatus, Vec<u8>, Vec<u8>) {
    let maximum = usize::try_from(request.limits().output().get()).unwrap_or(usize::MAX);
    let (mut status, mut stdout, mut stderr) = outcome.into_parts();
    if stdout.len().saturating_add(stderr.len()) > maximum {
        stdout.truncate(maximum);
        stderr.truncate(maximum.saturating_sub(stdout.len()));
        status = ExitStatus::OutputLimit;
    }
    (status, stdout, stderr)
}
