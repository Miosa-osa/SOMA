//! What one live resize reports, and when it is a failure.

use soma_local::{DimensionState, LocalRuntime, ResizeFailure, ResizeOutcome, ResizeRequest};

use crate::{
    exit::ProcessExit,
    model::{FailureBody, ResizeReport, Response, ResultBody},
};

use super::Execution;

/// Changes a hosted sandbox's CPU and memory and reports what each dimension ended as.
pub(super) fn resize(
    runtime: &LocalRuntime,
    command: &'static str,
    instance_id: soma::InstanceId,
    request: ResizeRequest,
) -> Execution {
    match runtime.resize_machine(&instance_id, request) {
        Ok(outcome) => resized(command, instance_id, request, outcome),
        Err(failure) => {
            let (code, message, exit) = match failure {
                ResizeFailure::NotFound => (
                    "machine_not_found",
                    "no hosted sandbox with this identity is reachable",
                    ProcessExit::NotFound,
                ),
                ResizeFailure::Unavailable => (
                    "resize_unavailable",
                    "the process holding the sandbox did not answer",
                    ProcessExit::BackendFailure,
                ),
            };
            Execution {
                response: Response::failure(command, FailureBody::new(code, message, false)),
                exit,
            }
        }
    }
}

/// Reports what a resize that was attempted ended as.
///
/// Any requested dimension the sandbox does not now have in full is a conflict, not a success, so
/// a script never reads a zero exit as "the sandbox now has what I asked for". What did change is
/// still in effect, and the report beside the error carries both dimensions.
fn resized(
    command: &'static str,
    instance_id: soma::InstanceId,
    request: ResizeRequest,
    outcome: ResizeOutcome,
) -> Execution {
    let missed = request.cpu_count.is_some() && !in_effect(outcome.cpu.state)
        || request.memory_mb.is_some() && !in_effect(outcome.memory.state);
    let applied_live = outcome.applied_live();
    let body = ResultBody::Resize(ResizeReport::new(instance_id, outcome));
    if !missed {
        return Execution {
            response: Response::success(command, body),
            exit: ProcessExit::Success,
        };
    }
    let error = if applied_live {
        FailureBody::new(
            "resize_partially_applied",
            "the sandbox applied only part of the change live",
            false,
        )
    } else {
        FailureBody::new(
            "resize_not_applied",
            "the sandbox could not apply the change live",
            false,
        )
    };
    Execution {
        response: Response::failure_with_result(command, body, error),
        exit: ProcessExit::Conflict,
    }
}

/// Whether the machine now has all of what this dimension was asked for.
const fn in_effect(state: DimensionState) -> bool {
    matches!(
        state,
        DimensionState::AppliedLive | DimensionState::Unchanged
    )
}

#[cfg(test)]
mod tests {
    use soma_local::{CpuResize, MemoryResize};

    use super::*;

    fn ended(cpu: DimensionState, memory: DimensionState) -> (Option<&'static str>, ProcessExit) {
        let request = ResizeRequest {
            cpu_count: Some(2),
            memory_mb: Some(2_048),
        };
        let outcome = ResizeOutcome {
            host_pid: 1,
            cpu: CpuResize {
                state: cpu,
                requested: Some(2),
                applied: 2,
                booted: 2,
                reason: None,
            },
            memory: MemoryResize {
                state: memory,
                requested_mb: Some(2_048),
                plugged_mb: 0,
                total_mb: 1_024,
                booted_mb: 1_024,
                ceiling_mb: 4_096,
                reason: None,
            },
        };
        let instance = soma::InstanceId::new("22222222222222222222222222222222").expect("instance");
        let execution = resized("machine.resize", instance, request, outcome);
        assert!(execution.response.result().is_some());
        (execution.response.error().map(|e| e.code), execution.exit)
    }

    #[test]
    fn a_zero_exit_means_every_requested_dimension_is_in_effect() {
        use DimensionState::{AppliedLive, Failed, Partial, Unchanged, Unsupported};

        assert_eq!(ended(AppliedLive, Unchanged), (None, ProcessExit::Success));
        for (cpu, memory) in [(AppliedLive, Failed), (Unchanged, Partial)] {
            assert_eq!(
                ended(cpu, memory),
                (Some("resize_partially_applied"), ProcessExit::Conflict)
            );
        }
        assert_eq!(
            ended(Unchanged, Unsupported),
            (Some("resize_not_applied"), ProcessExit::Conflict)
        );
    }
}
