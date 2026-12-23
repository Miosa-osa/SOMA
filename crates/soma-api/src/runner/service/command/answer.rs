//! What a finished command answers.

use std::time::Instant;

use soma::ManagedFailure;

use crate::{
    facade::CommandOutcome,
    runner::{
        backend::{Busy, CallTiming},
        public_wire::{self, PlatformError},
        service::{RunnerResponse, outcome},
    },
};

/// What one command produced, in the terms the exec endpoint answers it in.
pub(in crate::runner::service) enum Ran {
    /// The command ended: its exit code, and the output it produced.
    Exited {
        exit_code: i32,
        stdout: String,
        stderr: String,
    },
    /// The command produced no result, and this is the answer the exec endpoint gives.
    Failed(PlatformError),
}

/// Reads one finished facade command call.
///
/// This is the whole of the rule that turns a command's outcome into an answer: a command that
/// ended has an exit code, a command that produced no result is answered by what stopped it, and
/// a command the engine named is answered by [`outcome::failure_error`]. Every door onto a
/// command reads it here, so `exec` and a create-and-run can never disagree about one.
pub(in crate::runner::service) fn ran(outcome: Result<CommandOutcome, ManagedFailure>) -> Ran {
    match outcome {
        Ok(executed) => match outcome::exit_code(executed.status) {
            Some(exit_code) => Ran::Exited {
                exit_code,
                stdout: String::from_utf8_lossy(&executed.stdout).into_owned(),
                stderr: String::from_utf8_lossy(&executed.stderr).into_owned(),
            },
            // The fast lane only ever answered a command that ended; anything else decoded as an
            // invalid receipt and was answered as an unavailable agent.
            None => Ran::Failed(PlatformError::agent_unavailable()),
        },
        Err(failure) => Ran::Failed(outcome::failure_error(&failure)),
    }
}

/// The answer to one finished command, and its exit code when it exited.
pub(super) fn executed_answer(
    outcome: Result<(Result<CommandOutcome, ManagedFailure>, CallTiming), Busy>,
    started: Instant,
) -> (RunnerResponse, Option<i32>) {
    let outcome = match outcome {
        Ok((command, _)) => command,
        Err(Busy) => return (RunnerResponse::runtime_busy(), None),
    };
    match ran(outcome) {
        Ran::Exited {
            exit_code,
            stdout,
            stderr,
        } => {
            let body = public_wire::encode(&public_wire::Executed {
                data: public_wire::ExecutedData {
                    exit_code,
                    stderr: &stderr,
                    stdout: &stdout,
                },
            });
            let response = RunnerResponse::new(200, body).header(
                "x-miosa-soma-server-tti-us",
                started.elapsed().as_micros().to_string(),
            );
            (response, Some(exit_code))
        }
        Ran::Failed(error) => (RunnerResponse::platform(&error), None),
    }
}
