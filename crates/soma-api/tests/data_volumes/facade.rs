//! `SandboxFacade` forwarding for `DataVolumeHost`.

use soma::{
    DestroyMachineRequest, ExecuteMachineRequest, FileMachineRequest, InspectMachineRequest,
    InstanceId, LaunchMachineRequest, MachineListing, MachineRelease, ManagedFailure,
    PtyMachineRequest, StopMachineRequest, TerminalCensus,
};
use soma_api::{
    CommandOutcome, FileOutcome, LifecycleOutcome, SandboxFacade, SandboxSnapshot, TerminalOutcome,
};

use super::DataVolumeHost;

impl SandboxFacade for DataVolumeHost {
    fn hosts_addressable_sandboxes(&self) -> bool {
        self.inner.hosts_addressable_sandboxes()
    }
    fn launch(&mut self, req: LaunchMachineRequest) -> Result<LifecycleOutcome, ManagedFailure> {
        let id = req.instance_id().clone();
        let mut out = self.inner.launch(req)?;
        out.instance_id = id;
        Ok(out)
    }
    fn inspect(&mut self, req: InspectMachineRequest) -> Result<SandboxSnapshot, ManagedFailure> {
        self.inner.inspect(req)
    }
    fn execute(&mut self, req: ExecuteMachineRequest) -> Result<CommandOutcome, ManagedFailure> {
        self.inner.execute(req)
    }
    fn file(&mut self, req: FileMachineRequest) -> Result<FileOutcome, ManagedFailure> {
        self.inner.file(req)
    }
    fn terminal(&mut self, req: PtyMachineRequest) -> Result<TerminalOutcome, ManagedFailure> {
        self.inner.terminal(req)
    }
    fn list(&mut self) -> Result<MachineListing, ManagedFailure> {
        self.inner.list()
    }
    fn terminal_census(&mut self) -> Result<TerminalCensus, ManagedFailure> {
        self.inner.terminal_census()
    }
    fn release(&mut self, id: &InstanceId) -> Result<MachineRelease, ManagedFailure> {
        self.inner.release(id)
    }
    fn stop(&mut self, req: StopMachineRequest) -> Result<LifecycleOutcome, ManagedFailure> {
        self.locks.lock().unwrap().clear();
        self.inner.stop(req)
    }
    fn destroy(&mut self, req: DestroyMachineRequest) -> Result<LifecycleOutcome, ManagedFailure> {
        let id = req.instance_id().as_str().to_owned();
        self.destroyed_instances.push(id.clone());
        self.locks.lock().unwrap().retain(|(i, _), _| i != &id);
        self.inner.destroy(req)
    }
}
