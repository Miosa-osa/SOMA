//! The command route, and what it answers for a command the guest stopped.
//!
//! A command that ran past its deadline or its output allowance did run: the guest killed it and
//! reported what it had written until then. The refusal keeps its status and code, and carries
//! that output in the place a completed command would have put it, so a caller is not told that
//! a command with side effects produced nothing.

use soma::{CommandStatus, ManagedFailure, RunFailureKind};

use super::{parse, success};
use crate::{
    envelope::{ApiError, failure_body_with_result},
    facade::SandboxFacade,
    failure::managed_error,
    http::{request::Request, response::Response},
    report::{CommandReport, OutputBytes, command_status},
    wire::RunCommandBody,
};

pub(super) fn run<F: SandboxFacade + ?Sized>(
    facade: &mut F,
    operation: &'static str,
    instance_id: soma::InstanceId,
    request: &Request,
) -> Result<Response, ApiError> {
    let request = parse::<RunCommandBody>(&request.body)?
        .into_facade(instance_id)?
        .asked_by(request.caller.clone());
    let outcome = match facade.execute(request) {
        Ok(outcome) => outcome,
        Err(failure) => {
            let error = managed_error(&failure);
            return stopped(&failure).map_or(Err(error), |report| {
                let body = failure_body_with_result(operation, error, &report);
                Ok(Response::new(error.status(), body))
            });
        }
    };
    Ok(success(
        200,
        operation,
        &CommandReport {
            instance_id: outcome.instance_id,
            execution: command_status(outcome.status)?,
            stdout: OutputBytes::new(&outcome.stdout),
            stderr: OutputBytes::new(&outcome.stderr),
        },
        Some(&outcome.receipt),
    ))
}

/// The report of a command the guest stopped, when the engine kept the output it had captured.
///
/// Only the two outcomes the guest agent itself reports qualify. Every other failure either ran
/// nothing or was not observed, so it has no output a caller could rely on.
fn stopped(failure: &ManagedFailure) -> Option<CommandReport> {
    let ManagedFailure::Operation(run) = failure else {
        return None;
    };
    let execution = match run.kind() {
        RunFailureKind::TimedOut => CommandStatus::TimedOut,
        RunFailureKind::OutputLimitExceeded => CommandStatus::OutputLimitExceeded,
        _ => return None,
    };
    let output = run.output()?;
    Some(CommandReport {
        instance_id: run.receipt().instance_id().clone(),
        execution,
        stdout: OutputBytes::new(output.stdout()),
        stderr: OutputBytes::new(output.stderr()),
    })
}
