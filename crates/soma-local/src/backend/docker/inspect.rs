use soma::{
    BackendFailure, BackendFailureKind, BackendKind, EgressPolicy, InspectionObservation,
    InspectionRequest, MachineState,
};

use super::DockerBackend;
use super::container::{ContainerState, container_name, state};
use super::network::effective_network;

impl DockerBackend {
    pub(in crate::backend) fn inspect(
        &mut self,
        request: InspectionRequest<'_>,
    ) -> Result<InspectionObservation, BackendFailure> {
        let name = container_name(request.instance_id());
        let state = match state(&name) {
            ContainerState::Running => MachineState::Ready,
            ContainerState::Paused => MachineState::Paused,
            // The engine asks for liveness next, and reports a container that ended as stopped.
            ContainerState::Changing
            | ContainerState::Stopped
            | ContainerState::Absent
            | ContainerState::Unreachable => {
                return Err(self.failure(request.operation_id(), BackendFailureKind::Unavailable));
            }
        };
        let mode = if request.shape().capabilities().network_policy().egress()
            == EgressPolicy::Unrestricted
        {
            "bridge"
        } else {
            "none"
        };
        Ok(InspectionObservation::observed(
            request,
            BackendKind::DockerContainer,
            state,
            effective_network(mode),
            self.clocks.elapsed_ns(request.operation_id()),
        ))
    }
}
