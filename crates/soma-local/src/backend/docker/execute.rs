use std::time::Duration;

use soma::{
    BackendFailure, BackendFailureKind, CommandObservation, CommandStatus, CommandTimes,
    ExecutionRequest, ObservedOutput,
};

use super::DockerBackend;
use super::command::command_announced;
use super::container::{ContainerState, container_name, state};
use super::process;
use super::start::{self, Start};
use super::stop::kill;

/// The container had no room to start another process, which its process limit makes the usual
/// reason for a running container to start nothing.
const EAGAIN: i32 = 11;

impl DockerBackend {
    pub(in crate::backend) fn execute(
        &mut self,
        request: ExecutionRequest<'_>,
    ) -> Result<CommandObservation, BackendFailure> {
        let operation = request.operation_id();
        let started = self.clocks.elapsed_ns(operation);
        let name = container_name(request.instance_id());
        let mut args: Vec<String> = ["exec", &name, "/bin/sh", "-c", start::SCRIPT, "sh"]
            .map(ToOwned::to_owned)
            .into();
        args.push(request.command().executable().to_owned());
        args.extend(request.command().arguments().iter().map(ToOwned::to_owned));
        let result = command_announced(
            &args,
            Duration::from_millis(request.limits().timeout_ms()),
            request.limits().max_output_bytes(),
        );
        let status = outcome(&name, &result).map_err(|kind| self.failure(operation, kind))?;
        Ok(CommandObservation::new(
            operation.clone(),
            request.instance_id().clone(),
            status,
            ObservedOutput::new(
                result.stdout.bytes,
                result.stdout.observed,
                result.stderr.bytes,
                result.stderr.observed,
            ),
            CommandTimes::new(started, self.clocks.elapsed_ns(operation)),
        ))
    }
}

/// What became of the command, once nothing of one that had to be stopped is left running.
///
/// Killing the client leaves the command running, so it is stopped inside the container. One that
/// could not be proven stopped is a failure, which releases the container.
fn outcome(name: &str, result: &process::Result) -> Result<CommandStatus, BackendFailureKind> {
    let stopped = if result.output_limited {
        Some((
            CommandStatus::OutputLimitExceeded,
            BackendFailureKind::OutputLimit,
        ))
    } else if result.timed_out {
        Some((CommandStatus::TimedOut, BackendFailureKind::Timeout))
    } else {
        None
    };
    match (Start::read(result.announced.as_ref()), stopped) {
        (Start::Refused { errno }, _) => Ok(CommandStatus::SpawnFailed { errno }),
        (Start::Started { since }, Some((status, unproven))) => {
            kill(name, since).then_some(status).ok_or(unproven)
        }
        // It may still be on its way to starting, and nothing names it to stop it.
        (Start::Silent, Some((_, unproven))) => Err(unproven),
        (Start::Started { .. }, None) => {
            ended(name, result).map(|code| CommandStatus::Exited { code })
        }
        (Start::Silent, None) => match ended(name, result)? {
            0 => Err(BackendFailureKind::Unavailable),
            _ => Ok(CommandStatus::SpawnFailed { errno: EAGAIN }),
        },
    }
}

/// The exit code of `docker exec`, when it can be the command's.
///
/// The client exits non-zero for its own errors as well as for the command's, so a non-zero exit
/// is the command's only when the container is still there to have run it.
fn ended(name: &str, result: &process::Result) -> Result<i32, BackendFailureKind> {
    let code = result
        .status
        .and_then(|status| status.code())
        .ok_or(BackendFailureKind::Unavailable)?;
    if code == 0 {
        return Ok(code);
    }
    match state(name) {
        ContainerState::Running => Ok(code),
        ContainerState::Paused => Err(BackendFailureKind::SandboxPaused),
        ContainerState::Changing
        | ContainerState::Stopped
        | ContainerState::Absent
        | ContainerState::Unreachable => Err(BackendFailureKind::Unavailable),
    }
}
