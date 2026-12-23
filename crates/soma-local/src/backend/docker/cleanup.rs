use soma::{
    CleanupEvidence, CleanupMethod, CleanupObservation, CleanupReason, CleanupRequest, CleanupTimes,
};

use super::DockerBackend;
use super::command::{CONTROL_TIMEOUT, command};
use super::container::{Removal, container_name, remove};

/// How long, in seconds, a stopped sandbox's processes have to end before they are killed.
const STOP_GRACE_SECS: &str = "10";

impl DockerBackend {
    pub(in crate::backend) fn cleanup(
        &mut self,
        request: CleanupRequest<'_>,
    ) -> CleanupObservation {
        let started = self.clocks.elapsed_ns(request.operation_id());
        let evidence = release(&container_name(request.instance_id()), request.reason());
        CleanupObservation::new(
            request.operation_id().clone(),
            request.instance_id().clone(),
            evidence,
            CleanupTimes::new(started, self.clocks.elapsed_ns(request.operation_id())),
        )
    }
}

/// Removal is attempted whatever is believed of the container, and only its result decides.
fn release(name: &str, reason: CleanupReason) -> CleanupEvidence {
    let method = if reason == CleanupReason::GracefulStop {
        stop(name)
    } else {
        CleanupMethod::Forced
    };
    let evidence = match remove(name) {
        Removal::Removed => CleanupEvidence::complete_owned_machine(),
        // A run launched the container it now releases, so its evidence names an owned machine
        // even when the container went away by itself. Anywhere else an absent container is
        // nothing owned: a launch refused before it made one, or a sandbox lost before this call.
        Removal::Nothing if reason == CleanupReason::RunCompleted => {
            CleanupEvidence::complete_owned_machine()
        }
        Removal::Nothing => return CleanupEvidence::not_owned(),
        Removal::Failed => CleanupEvidence::incomplete_owned_machine(),
    };
    evidence.with_method(method)
}

/// Asks the container to end, and reports whether it did so without being killed.
///
/// Its init exits with zero only after every process in the container has ended on `SIGTERM`.
fn stop(name: &str) -> CleanupMethod {
    let stopped = command(&["stop", "--time", STOP_GRACE_SECS, name], CONTROL_TIMEOUT);
    let ended = stopped.succeeded().then(|| {
        command(
            &["inspect", "--format", "{{.State.ExitCode}}", name],
            CONTROL_TIMEOUT,
        )
    });
    match ended {
        Some(code) if code.succeeded() && code.stdout.bytes.trim_ascii() == b"0" => {
            CleanupMethod::Graceful
        }
        _ => CleanupMethod::GracefulThenForced,
    }
}
