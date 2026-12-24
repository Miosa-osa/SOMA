//! The one answer a failed stop gives that no other operation does.
//!
//! A stop that finds a command whose process died releases the sandbox and reports the
//! interruption under the command's receipt, without recording itself. The record it leaves is an
//! ended Instance with its cleanup complete, which the identical stop then records as stopped. So
//! this interruption may be sent again, where a command that finds the same thing may not: its
//! sandbox is gone and asking again can only find none.

use soma::{ManagedFailure, RunFailureKind};

use crate::{exit::ProcessExit, model::FailureBody};

use super::super::Execution;
use super::{failure_details, managed_failure, operation_failure};

pub(in crate::app) fn stop_failure(
    command: &'static str,
    instance_id: soma::InstanceId,
    failure: &ManagedFailure,
) -> Execution {
    match failure {
        ManagedFailure::Operation(failure) => {
            operation_failure(command, instance_id, failure, stop_failure_details)
        }
        other => managed_failure(command, instance_id, other),
    }
}

/// What a stop reports for `kind`: every other operation's answer, except for an interruption.
pub(super) fn stop_failure_details(kind: RunFailureKind) -> (FailureBody, ProcessExit) {
    match kind {
        RunFailureKind::Interrupted => (
            FailureBody::new(
                "guest_interrupted",
                "a command was interrupted and its sandbox released before this stop was \
                 recorded; send the stop again to record it",
                true,
            ),
            ProcessExit::BackendFailure,
        ),
        other => failure_details(other),
    }
}
