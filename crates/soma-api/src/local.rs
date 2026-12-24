use soma::{
    DestroyMachineRequest, ExecuteMachineRequest, ExecutionReceipt, FileMachineRequest,
    InspectMachineRequest, LaunchMachineRequest, MachineListing, ManagedFailure, ManagedStateError,
    PtyMachineRequest, StopMachineRequest,
};
use soma_local::{LocalFailure, LocalRuntime, LocalRuntimeConfig};

use crate::facade::{
    CommandOutcome, FileOutcome, LifecycleOutcome, SandboxFacade, SandboxSnapshot, TerminalOutcome,
};
use crate::{owners::Owners, volumes::VolumeClient};

/// How long a stop, a destroy or a suspension waits for another operation to let go of its
/// sandbox before it is answered `429 turn_busy`.
///
/// A stop waits for the command its sandbox is running, and a command may run for a day. The
/// request holds a pooled facade for as long as it waits, so the wait has an end.
pub const TERMINATION_TURN_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

/// The production facade: a durable local runtime, driven exactly as the CLI drives it.
///
/// Each instance owns one open runtime. The server opens one per connection rather than sharing
/// a single runtime across threads, because the durable file state store is already the
/// cross-process serialization point and sharing a runtime would add a second, weaker one.
pub struct LocalFacade {
    runtime: LocalRuntime,
    volumes: VolumeClient,
    owners: Owners,
}

impl LocalFacade {
    /// Opens the configured local runtime.
    ///
    /// The runtime gives up a stop, a destroy or a suspension that has waited
    /// [`TERMINATION_TURN_WAIT`] for its sandbox, because this facade is lent from a pool.
    ///
    /// # Errors
    ///
    /// Returns the typed local setup failure when backend selection, probing, or state-store
    /// setup cannot be completed safely.
    pub fn open(config: LocalRuntimeConfig) -> Result<Self, LocalFailure> {
        let owners = Owners::under_state_root(config.state_root());
        let mut runtime = LocalRuntime::open(config)?;
        runtime.bound_termination_wait(TERMINATION_TURN_WAIT);
        Ok(Self {
            owners,
            runtime,
            volumes: VolumeClient::from_env(),
        })
    }

    /// Whether this facade's runtime can give a sandbox the network `policy` describes.
    #[must_use]
    pub fn serves_network(&self, policy: &soma::NetworkPolicy) -> bool {
        self.runtime.serves_network(policy)
    }

    /// What the automatic sizing reads and changes sandboxes with, apart from this facade.
    #[must_use]
    pub fn automatic_resizer(&self) -> soma_local::Resizer {
        self.runtime.automatic_resizer()
    }
}

mod storage;
mod workspace;

impl SandboxFacade for LocalFacade {
    fn hosts_addressable_sandboxes(&self) -> bool {
        self.runtime.machine_hosting() == soma_local::MachineHosting::OutlivesProcess
    }

    fn holds_egress_windows(&self) -> bool {
        self.runtime.holds_egress_windows()
    }

    fn launch(
        &mut self,
        request: LaunchMachineRequest,
    ) -> Result<LifecycleOutcome, ManagedFailure> {
        let outcome = self.runtime.launch_machine(request)?;
        Ok(lifecycle(outcome.receipt()))
    }

    fn restore_owner(
        &mut self,
        instance: &soma::InstanceId,
    ) -> Result<Option<soma::MachineName>, ManagedFailure> {
        self.runtime.restore_owner(instance)
    }

    fn recorded_shape(
        &mut self,
        instance: &soma::InstanceId,
    ) -> Result<Option<soma::MachineShape>, ManagedFailure> {
        self.runtime.recorded_shape(instance)
    }

    fn restore(
        &mut self,
        request: LaunchMachineRequest,
        checkpoint: &soma::OperationId,
    ) -> Result<LifecycleOutcome, ManagedFailure> {
        let outcome = self.runtime.restore_machine(request, checkpoint)?;
        Ok(lifecycle(outcome.receipt()))
    }

    fn fork(
        &mut self,
        request: LaunchMachineRequest,
        source: &soma::InstanceId,
        checkpoint: &soma::OperationId,
    ) -> Result<LifecycleOutcome, ManagedFailure> {
        let outcome = self.runtime.fork_machine(request, source, checkpoint)?;
        Ok(lifecycle(outcome.receipt()))
    }

    fn inspect(
        &mut self,
        request: InspectMachineRequest,
    ) -> Result<SandboxSnapshot, ManagedFailure> {
        let outcome = self.runtime.inspect_machine(request)?;
        let receipt = outcome.receipt();
        Ok(SandboxSnapshot {
            instance_id: receipt.instance_id().clone(),
            state: outcome.state(),
            backend: receipt.backend(),
            receipt: receipt.clone(),
            machine_lost: outcome.machine_lost(),
            shut_down_by_guest: self.runtime.shut_down_by_guest(receipt.instance_id()),
        })
    }

    fn execute(
        &mut self,
        request: ExecuteMachineRequest,
    ) -> Result<CommandOutcome, ManagedFailure> {
        let outcome = self.runtime.execute_machine(request)?;
        let receipt = outcome.receipt();
        Ok(CommandOutcome {
            instance_id: receipt.instance_id().clone(),
            status: *receipt.terminal_status(),
            stdout: outcome.output().stdout().to_vec(),
            stderr: outcome.output().stderr().to_vec(),
            receipt: receipt.clone(),
        })
    }

    fn execute_streaming(
        &mut self,
        request: ExecuteMachineRequest,
        sink: soma::OutputSink<'_>,
    ) -> Result<CommandOutcome, ManagedFailure> {
        let outcome = self.runtime.execute_machine_streaming(request, sink)?;
        let receipt = outcome.receipt();
        Ok(CommandOutcome {
            instance_id: receipt.instance_id().clone(),
            status: *receipt.terminal_status(),
            stdout: outcome.output().stdout().to_vec(),
            stderr: outcome.output().stderr().to_vec(),
            receipt: receipt.clone(),
        })
    }

    fn file(&mut self, request: FileMachineRequest) -> Result<FileOutcome, ManagedFailure> {
        let outcome = self.runtime.file_machine(request)?;
        Ok(FileOutcome {
            instance_id: outcome.instance_id().clone(),
            operation: outcome.operation().name(),
            answer: outcome.answer().clone(),
        })
    }

    fn terminal(&mut self, request: PtyMachineRequest) -> Result<TerminalOutcome, ManagedFailure> {
        let outcome = self.runtime.pty_machine(request)?;
        Ok(TerminalOutcome {
            instance_id: outcome.instance_id().clone(),
            operation: outcome.operation().name(),
            answer: outcome.answer().clone(),
        })
    }

    fn list(&mut self) -> Result<MachineListing, ManagedFailure> {
        self.runtime.list_machines_reporting_unreadable()
    }

    /// Reads the one record, so a create does not pay for a listing of the whole host.
    ///
    /// A record of a destroyed sandbox or a failed launch holds no sandbox, and a new create may
    /// replace it, so it reads as not held.
    fn holds(&mut self, instance_id: &soma::InstanceId) -> Result<bool, ManagedFailure> {
        let operation = soma::OperationId::new(uuid::Uuid::new_v4().simple().to_string())
            .map_err(|_| ManagedFailure::State(ManagedStateError::OperationConflict))?;
        let read = self
            .runtime
            .inspect_machine(InspectMachineRequest::new(operation, instance_id.clone()));
        match read {
            Err(ManagedFailure::State(ManagedStateError::MachineNotFound)) => Ok(false),
            Err(failure @ ManagedFailure::StateStore(_)) => Err(failure),
            // Any other refusal is about a sandbox whose record is there.
            Ok(_) | Err(_) => Ok(true),
        }
    }

    fn has_record(&mut self, instance_id: &soma::InstanceId) -> Result<bool, ManagedFailure> {
        self.runtime.has_record(instance_id)
    }

    fn terminal_census(&mut self) -> Result<soma::TerminalCensus, ManagedFailure> {
        self.runtime.terminal_census()
    }

    fn release(
        &mut self,
        instance_id: &soma::InstanceId,
    ) -> Result<soma::MachineRelease, ManagedFailure> {
        self.runtime.release_machine(instance_id)
    }

    fn stop(&mut self, request: StopMachineRequest) -> Result<LifecycleOutcome, ManagedFailure> {
        let outcome = self.runtime.stop_machine(request)?;
        Ok(lifecycle(outcome.receipt()))
    }

    fn capacity(&mut self) -> Option<soma_local::capacity::HostCapacity> {
        Some(self.runtime.capacity())
    }

    fn destroy(
        &mut self,
        request: DestroyMachineRequest,
    ) -> Result<LifecycleOutcome, ManagedFailure> {
        let outcome = self.runtime.destroy_machine(request)?;
        Ok(lifecycle(outcome.receipt()))
    }

    fn pause(&mut self, instance_id: &soma::InstanceId) -> Result<(), soma_local::PauseFailure> {
        self.runtime.pause_machine(instance_id)
    }

    fn resume(&mut self, instance_id: &soma::InstanceId) -> Result<(), soma_local::ResumeFailure> {
        self.runtime.resume_machine(instance_id)
    }

    fn resize(
        &mut self,
        instance_id: &soma::InstanceId,
        request: soma_local::ResizeRequest,
    ) -> Result<soma_local::ResizeOutcome, soma_local::ResizeFailure> {
        self.runtime.resize_machine(instance_id, request)
    }

    fn set_egress(
        &mut self,
        instance_id: &soma::InstanceId,
        request: soma_local::EgressSetRequest,
    ) -> Result<soma_local::EgressSetOutcome, soma_local::EgressSetFailure> {
        self.runtime.set_egress_machine(instance_id, request)
    }

    #[cfg(unix)]
    fn tunnel(
        &mut self,
        instance_id: &soma::InstanceId,
        port: u16,
    ) -> Result<crate::tunnel::GuestStream, soma_local::TunnelFailure> {
        self.runtime.tunnel_machine(instance_id, port)
    }
}

/// Reads the instance identity back out of the receipt rather than off the request.
///
/// The receipt is the engine's own account of what it acted on, so taking the identity from it
/// means the response can never name a sandbox the engine did not actually touch.
fn lifecycle(receipt: &ExecutionReceipt) -> LifecycleOutcome {
    LifecycleOutcome {
        instance_id: receipt.instance_id().clone(),
        receipt: receipt.clone(),
    }
}
