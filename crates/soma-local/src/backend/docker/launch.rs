use soma::{
    BackendFailure, BackendFailureKind, BackendKind, DigestBinding, EffectiveShape, IsolationClass,
    LaunchObservation, LaunchRequest, LaunchTimes, Observation, ObservationUnavailable,
    PreparationClass,
};

use super::DockerBackend;
use super::command::{CONTROL_OUTPUT_LIMIT, CONTROL_TIMEOUT, command, command_owned};
use super::container::{container_name, remove};
use super::network::{effective_network, network_mode};
use super::resolve::DockerPreparedWorkload;

/// The container's init: it holds the container open, and on `docker stop` passes the request to
/// every process and exits with zero once all of them have ended.
const INIT_SCRIPT: &str = r#"
trap 'trap "" TERM
    kill -TERM -1 2>/dev/null
    while set -- /proc/[0-9]*; [ "$#" -gt 1 ]; do sleep 0.05 2>/dev/null || sleep 1; done
    exit 0' TERM
while :; do sleep 3600 & wait "$!"; done
"#;

impl DockerBackend {
    pub(in crate::backend) fn launch(
        &mut self,
        request: &LaunchRequest<'_, Box<dyn std::any::Any + Send>>,
    ) -> Result<LaunchObservation, BackendFailure> {
        let operation = request.operation_id();
        let admitted = self.clocks.elapsed_ns(operation);
        // This backend keeps no prepared containers, so every launch here is on demand.
        if request.require_prepared() {
            return Err(self.failure(operation, BackendFailureKind::PreparedNotOffered));
        }
        let prepared = request
            .prepared()
            .downcast_ref::<DockerPreparedWorkload>()
            .ok_or_else(|| self.failure(operation, BackendFailureKind::WorkloadRejected))?;
        if prepared.identity != *request.workload() {
            return Err(self.failure(operation, BackendFailureKind::WorkloadRejected));
        }
        let name = container_name(request.instance_id());
        let network_mode = network_mode(request.shape().capabilities().network_policy())
            .ok_or_else(|| self.failure(operation, BackendFailureKind::Unsupported))?;
        let memory = format!("{}m", request.shape().memory_mib());
        let cpus = request.shape().vcpu_count().to_string();
        let args = vec![
            "create".to_owned(),
            // The image is the one resolution inspected, by its immutable identity.
            "--pull".to_owned(),
            "never".to_owned(),
            "--name".to_owned(),
            name.clone(),
            "--label".to_owned(),
            format!("com.miosa.soma.instance={}", request.instance_id().as_str()),
            "--cpus".to_owned(),
            cpus,
            "--memory".to_owned(),
            memory,
            "--pids-limit".to_owned(),
            "256".to_owned(),
            "--read-only".to_owned(),
            "--cap-drop".to_owned(),
            "ALL".to_owned(),
            "--security-opt".to_owned(),
            "no-new-privileges".to_owned(),
            "--tmpfs".to_owned(),
            "/tmp:rw,nosuid,nodev,size=64m".to_owned(),
            "--network".to_owned(),
            network_mode.to_owned(),
            "--entrypoint".to_owned(),
            "/bin/sh".to_owned(),
            prepared.image.clone(),
            "-c".to_owned(),
            INIT_SCRIPT.to_owned(),
        ];
        let created = command_owned(&args, CONTROL_TIMEOUT, CONTROL_OUTPUT_LIMIT);
        if !created.succeeded() {
            return Err(self.failure(operation, BackendFailureKind::GuestFailure));
        }
        let started = command(&["start", &name], CONTROL_TIMEOUT);
        if !started.succeeded() {
            let _ = remove(&name);
            return Err(self.failure(operation, BackendFailureKind::GuestFailure));
        }
        let launched = self.clocks.elapsed_ns(operation);
        let ready = self.clocks.elapsed_ns(operation);
        let shape = EffectiveShape::new(
            Observation::Observed(request.shape().vcpu_count()),
            Observation::Observed(request.shape().memory_mib()),
            Observation::Unavailable(ObservationUnavailable::NotVerified),
        )
        .map_err(|_| self.failure(operation, BackendFailureKind::IsolationFailure))?;
        Ok(LaunchObservation::new(
            operation.clone(),
            request.instance_id().clone(),
            request.workload().clone(),
            BackendKind::DockerContainer,
            IsolationClass::LinuxContainer,
            PreparationClass::OnDemand,
            DigestBinding::ObservedOnly,
            shape,
            effective_network(network_mode),
            LaunchTimes::new(admitted, launched, ready),
        ))
    }
}
