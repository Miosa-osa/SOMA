use std::path::PathBuf;

use soma::TerminalStatus;
use soma_local::{LocalFailureKind, LocalRuntime, LocalRuntimeConfig, probe_backend};

use crate::{
    BackendTarget, CommandResult, CommandStatus, DoctorReport, DoctorStatus, ExecutionReceipt,
    InspectResult, MachineResult, MachineState, RuntimeFailure, RuntimeFailureKind, RuntimeRequest,
    RuntimeResponse, ToolRuntime,
};

#[derive(Clone, Debug, Default)]
pub struct LocalToolRuntime {
    runtime_path: Option<PathBuf>,
    state_root: Option<PathBuf>,
    backend: Option<BackendTarget>,
}

impl LocalToolRuntime {
    #[must_use]
    pub const fn new(runtime_path: Option<PathBuf>, state_root: Option<PathBuf>) -> Self {
        Self {
            runtime_path,
            state_root,
            backend: None,
        }
    }

    /// Fixes the backend every call uses, as the person who starts the server chooses it.
    ///
    /// A call may then name this backend or leave the choice open, and any other name is refused.
    /// Without this, a call may name any backend that gives a sandbox its own machine, but not
    /// Docker: a container shares a kernel, and an agent does not get to trade that away.
    #[must_use]
    pub const fn with_backend(mut self, backend: BackendTarget) -> Self {
        self.backend = Some(backend);
        self
    }

    fn invoke_blocking(self, request: RuntimeRequest) -> Result<RuntimeResponse, RuntimeFailure> {
        if let RuntimeRequest::Doctor { backend } = request {
            return Ok(RuntimeResponse::Doctor(self.doctor(backend)));
        }
        let backend = self
            .allowed(request_backend(&request))
            .ok_or_else(|| RuntimeFailure::new(RuntimeFailureKind::Unsupported))?;
        // Every managed Machine tool names an Instance a later call must be able to reach, and
        // each call opens its own runtime, so the machine has to be held by a host rather than by
        // whichever call happened to create it. `soma_run` needs no host: it launches, runs, and
        // releases inside one call.
        let hosted = !matches!(request, RuntimeRequest::Run(_));
        let config =
            LocalRuntimeConfig::discover(selection(backend), self.runtime_path, self.state_root)
                .map_err(map_local_failure)?
                .with_hosted_machines(hosted);
        let mut runtime = LocalRuntime::open(config).map_err(map_local_failure)?;
        invoke_runtime(&mut runtime, request)
    }

    fn doctor(&self, backend: BackendTarget) -> DoctorReport {
        let Some(allowed) = self.allowed(backend) else {
            return DoctorReport {
                backend,
                status: DoctorStatus::Unsupported,
                supported_target: false,
                runtime_ready: false,
                production_ready: false,
            };
        };
        match probe_backend(selection(allowed), self.runtime_path.clone()) {
            Ok(probe) => DoctorReport {
                backend,
                status: DoctorStatus::ProbePassed,
                supported_target: true,
                runtime_ready: true,
                production_ready: probe.production_ready(),
            },
            Err(failure) => DoctorReport {
                backend,
                status: if failure.kind() == LocalFailureKind::UnsupportedTarget {
                    DoctorStatus::Unsupported
                } else {
                    DoctorStatus::ProbeFailed
                },
                supported_target: failure.kind() != LocalFailureKind::UnsupportedTarget,
                runtime_ready: false,
                production_ready: false,
            },
        }
    }
}

impl ToolRuntime for LocalToolRuntime {
    async fn invoke(&self, request: RuntimeRequest) -> Result<RuntimeResponse, RuntimeFailure> {
        let runtime = self.clone();
        tokio::task::spawn_blocking(move || runtime.invoke_blocking(request))
            .await
            .map_err(|_| RuntimeFailure::new(RuntimeFailureKind::Internal))?
    }
}

mod backend;
mod failure;

use self::backend::{request_backend, selection};
use self::failure::{map_managed_failure, map_run_failure, map_stop_failure, map_store_failure};

fn invoke_runtime(
    runtime: &mut LocalRuntime,
    request: RuntimeRequest,
) -> Result<RuntimeResponse, RuntimeFailure> {
    match request {
        RuntimeRequest::Doctor { .. } => unreachable!("doctor is handled before runtime setup"),
        RuntimeRequest::Run(request) => {
            let instance = request.instance_id().clone();
            runtime
                .run(request.into_facade())
                .map(|outcome| {
                    command_result(instance, outcome.receipt(), outcome.output())
                        .map(RuntimeResponse::Run)
                })
                .map_err(|failure| map_run_failure(&failure))?
        }
        RuntimeRequest::Launch(request) => {
            let instance = request.instance_id().clone();
            runtime
                .launch_machine(request.into_facade())
                .map(|outcome| {
                    machine_result(instance, MachineState::Ready, outcome.receipt())
                        .map(RuntimeResponse::Launch)
                })
                .map_err(|failure| map_managed_failure(&failure))?
        }
        RuntimeRequest::Exec(request) => {
            let instance = request.instance_id().clone();
            runtime
                .execute_machine(request.into_facade())
                .map(|outcome| {
                    command_result(instance, outcome.receipt(), outcome.output())
                        .map(RuntimeResponse::Exec)
                })
                .map_err(|failure| map_managed_failure(&failure))?
        }
        RuntimeRequest::File(request) => {
            let instance = request.instance_id().clone();
            runtime
                .file_machine(request.into_facade())
                .map(|outcome| {
                    Ok(RuntimeResponse::File(crate::FileResult::new(
                        instance,
                        outcome.operation().name(),
                        outcome.answer().clone(),
                    )))
                })
                .map_err(|failure| map_managed_failure(&failure))?
        }
        RuntimeRequest::Terminal(request) => {
            let instance = request.instance_id().clone();
            runtime
                .pty_machine(request.into_facade())
                .map(|outcome| {
                    Ok(RuntimeResponse::Terminal(crate::TerminalResult::new(
                        instance,
                        outcome.operation().name(),
                        outcome.answer().clone(),
                    )))
                })
                .map_err(|failure| map_managed_failure(&failure))?
        }
        RuntimeRequest::List { .. } => runtime
            .list_machines()
            .map(|entries| Ok(RuntimeResponse::List(crate::ListResult::new(entries))))
            .map_err(|failure| map_managed_failure(&failure))?,
        RuntimeRequest::Inspect(request) => {
            let instance = request.instance_id().clone();
            let backend = request.backend();
            runtime
                .inspect_machine(request.into_facade())
                .map(|outcome| {
                    receipt(outcome.receipt()).map(|receipt| {
                        RuntimeResponse::Inspect(InspectResult::new(
                            instance,
                            machine_state(outcome.state()),
                            backend,
                            Some(receipt),
                        ))
                    })
                })
                .map_err(|failure| map_managed_failure(&failure))?
        }
        RuntimeRequest::Stop(request) => {
            let instance = request.instance_id().clone();
            stopped(instance, runtime.stop_machine(request.into_facade()))
        }
        RuntimeRequest::Destroy(request) => {
            let instance = request.instance_id().clone();
            runtime
                .destroy_machine(request.into_facade())
                .map(|outcome| {
                    ended_result(instance, outcome.receipt()).map(RuntimeResponse::Destroy)
                })
                .map_err(|failure| map_managed_failure(&failure))?
        }
    }
}

/// Answers a stop from what the runtime said of it.
///
/// A failed stop has a table of its own, and this is the one place that chooses it. It takes the
/// runtime's answer rather than the runtime so the tests can hand it the engine's.
fn stopped(
    instance: soma::InstanceId,
    answer: Result<soma::MachineStop, soma::ManagedFailure>,
) -> Result<RuntimeResponse, RuntimeFailure> {
    match answer {
        Ok(outcome) => ended_result(instance, outcome.receipt()).map(RuntimeResponse::Stop),
        Err(failure) => Err(map_stop_failure(&failure)),
    }
}

fn command_result(
    instance: soma::InstanceId,
    evidence: &soma::ExecutionReceipt,
    output: &soma::CapturedOutput,
) -> Result<CommandResult, RuntimeFailure> {
    let status = terminal_status(*evidence.terminal_status())
        .ok_or_else(|| RuntimeFailure::new(RuntimeFailureKind::Internal))?;
    Ok(CommandResult::new(
        instance,
        status,
        output.stdout().to_vec(),
        output.stderr().to_vec(),
        receipt(evidence)?,
    ))
}

fn machine_result(
    instance: soma::InstanceId,
    state: MachineState,
    evidence: &soma::ExecutionReceipt,
) -> Result<MachineResult, RuntimeFailure> {
    Ok(MachineResult::new(instance, state, receipt(evidence)?))
}

/// A stop or a destroy, reported as what its receipt says the sandbox ended as.
///
/// A destroy that finds checkpoints published from the sandbox stops it and keeps them.
fn ended_result(
    instance: soma::InstanceId,
    evidence: &soma::ExecutionReceipt,
) -> Result<MachineResult, RuntimeFailure> {
    let state = match evidence.terminal_status() {
        TerminalStatus::Destroyed => MachineState::Destroyed,
        TerminalStatus::Stopped | TerminalStatus::Suspended => MachineState::Stopped,
        _ => return Err(RuntimeFailure::new(RuntimeFailureKind::Internal)),
    };
    machine_result(instance, state, evidence)
}

pub(super) fn receipt(
    evidence: &soma::ExecutionReceipt,
) -> Result<ExecutionReceipt, RuntimeFailure> {
    serde_json::to_value(evidence)
        .map_err(|_| RuntimeFailure::new(RuntimeFailureKind::Internal))
        .and_then(|value| {
            ExecutionReceipt::new(value)
                .map_err(|_| RuntimeFailure::new(RuntimeFailureKind::Internal))
        })
}

pub(super) const fn terminal_status(status: TerminalStatus) -> Option<CommandStatus> {
    match status {
        TerminalStatus::Exited { code } => Some(CommandStatus::Exited { code }),
        TerminalStatus::Signaled { signal } => Some(CommandStatus::Signaled { signal }),
        TerminalStatus::TimedOut => Some(CommandStatus::TimedOut),
        TerminalStatus::OutputLimitExceeded => Some(CommandStatus::OutputLimitExceeded),
        _ => None,
    }
}

const fn machine_state(state: soma::MachineState) -> MachineState {
    match state {
        soma::MachineState::Ready => MachineState::Ready,
        soma::MachineState::Paused => MachineState::Paused,
        soma::MachineState::Stopping => MachineState::Stopping,
        soma::MachineState::Stopped => MachineState::Stopped,
    }
}

const fn map_local_failure(failure: soma_local::LocalFailure) -> RuntimeFailure {
    RuntimeFailure::new(match failure.kind() {
        LocalFailureKind::InvalidConfiguration => RuntimeFailureKind::Rejected,
        LocalFailureKind::UnsupportedTarget => RuntimeFailureKind::Unsupported,
        LocalFailureKind::BackendUnavailable => RuntimeFailureKind::Unavailable,
        LocalFailureKind::StateStore(kind) => return map_store_failure(kind),
    })
}
