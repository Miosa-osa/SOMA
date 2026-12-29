use std::path::PathBuf;

use soma_local::{LocalFailureKind, LocalRuntime, LocalRuntimeConfig, probe_backend};

use crate::{
    BackendTarget, DoctorReport, DoctorStatus, InspectResult, MachineState, RuntimeFailure,
    RuntimeFailureKind, RuntimeRequest, RuntimeResponse, ToolRuntime,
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
mod results;

use self::backend::{request_backend, selection, served_by};
use self::failure::{map_managed_failure, map_run_failure, map_stop_failure, map_store_failure};
use self::results::{command_result, ended_result, machine_result, machine_state, receipt};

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
            .list_machines_reporting_unreadable()
            .map(|listing| {
                Ok(RuntimeResponse::List(crate::ListResult::from_listing(
                    listing,
                )))
            })
            .map_err(|failure| map_managed_failure(&failure))?,
        RuntimeRequest::Inspect(request) => {
            let instance = request.instance_id().clone();
            let backend = request.backend();
            runtime
                .inspect_machine(request.into_facade())
                .map(|outcome| {
                    let backend = served_by(outcome.receipt().backend()).unwrap_or(backend);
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

const fn map_local_failure(failure: soma_local::LocalFailure) -> RuntimeFailure {
    RuntimeFailure::new(match failure.kind() {
        LocalFailureKind::InvalidConfiguration => RuntimeFailureKind::Rejected,
        LocalFailureKind::UnsupportedTarget => RuntimeFailureKind::Unsupported,
        LocalFailureKind::BackendUnavailable => RuntimeFailureKind::Unavailable,
        LocalFailureKind::StateStore(kind) => return map_store_failure(kind),
    })
}
