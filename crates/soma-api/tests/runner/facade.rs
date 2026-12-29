//! A facade standing in for KVM, counting what the runner asked of it.

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

use soma::{
    DestroyMachineRequest, ExecuteMachineRequest, FileMachineRequest, InspectMachineRequest,
    LaunchMachineRequest, ManagedFailure, PtyMachineRequest, StopMachineRequest, TerminalStatus,
};
use soma_api::{
    CommandOutcome, FileOutcome, LifecycleOutcome, SandboxFacade, SandboxSnapshot, SandboxStorage,
    TerminalOutcome, runner::FacadeOpener,
};

use crate::support::receipt;

#[derive(Default)]
pub(crate) struct Engine {
    pub(crate) launches: AtomicUsize,
    /// The machine name each launch carried, in order.
    pub(crate) launched_names: Mutex<Vec<Option<String>>>,
    pub(crate) executes: AtomicUsize,
    pub(crate) destroys: AtomicUsize,
    pub(crate) inspects: AtomicUsize,
    #[cfg(unix)]
    pub(crate) tunnels: AtomicUsize,
    /// What the next resizes answer; `None` is a backend that cannot resize.
    pub(crate) resize_outcome: Mutex<Option<soma_api::ResizeOutcome>>,
    pub(crate) resizes: Mutex<Vec<soma_api::ResizeRequest>>,
    /// Why the next tunnels are refused; `None` connects them to an echoing guest.
    #[cfg(unix)]
    pub(crate) tunnel_failure: Mutex<Option<soma_api::TunnelFailure>>,
    /// The guest's files, by path; directories are only the prefixes of the paths under them.
    pub(crate) files: Mutex<std::collections::BTreeMap<Vec<u8>, Vec<u8>>>,
    /// The next destroy waits here until the test lets it go, as one waiting for its sandbox's
    /// turn behind a command does.
    pub(crate) destroy_gate: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
    /// The next file operation waits here as `destroy_gate` says of a destroy.
    pub(crate) file_gate: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
    /// A write at or past this offset finds the sandbox running a command, and so does every file
    /// operation after it, until this is taken away. Any other operation is at offset 0.
    pub(crate) busy_from: Mutex<Option<u64>>,
    /// Another command has the sandbox's turn, so the next ones wait until this is taken away.
    pub(crate) turn_held: AtomicBool,
    /// A ranged read at or past this offset finds the sandbox gone.
    pub(crate) reads_fail_from: Mutex<Option<u64>>,
}

impl Engine {
    fn is_busy_at(&self, offset: u64) -> bool {
        let mut busy_from = self.busy_from.lock().expect("busy");
        let busy = busy_from.is_some_and(|from| offset >= from);
        if busy {
            *busy_from = Some(0);
        }
        busy
    }
}

pub(crate) struct FakeFacade(Arc<Engine>);

impl SandboxFacade for FakeFacade {
    fn hosts_addressable_sandboxes(&self) -> bool {
        true
    }

    fn resize(
        &mut self,
        _: &soma::InstanceId,
        request: soma_api::ResizeRequest,
    ) -> Result<soma_api::ResizeOutcome, soma_api::ResizeFailure> {
        self.0.resizes.lock().expect("resizes").push(request);
        self.0
            .resize_outcome
            .lock()
            .expect("outcome")
            .clone()
            .ok_or(soma_api::ResizeFailure::Unavailable)
    }

    #[cfg(unix)]
    fn tunnel(
        &mut self,
        _instance_id: &soma::InstanceId,
        port: u16,
    ) -> Result<std::os::unix::net::UnixStream, soma_api::TunnelFailure> {
        self.0.tunnels.fetch_add(1, Ordering::SeqCst);
        match *self.0.tunnel_failure.lock().expect("failure") {
            Some(failure) => Err(failure),
            None => Ok(echo_guest(port)),
        }
    }

    fn launch(
        &mut self,
        request: LaunchMachineRequest,
    ) -> Result<LifecycleOutcome, ManagedFailure> {
        self.0.launches.fetch_add(1, Ordering::SeqCst);
        self.0
            .launched_names
            .lock()
            .expect("names")
            .push(request.machine_name().map(|name| name.as_str().to_owned()));
        let receipt = receipt();
        Ok(LifecycleOutcome {
            instance_id: receipt.instance_id().clone(),
            receipt,
        })
    }

    fn inspect(&mut self, _: InspectMachineRequest) -> Result<SandboxSnapshot, ManagedFailure> {
        self.0.inspects.fetch_add(1, Ordering::SeqCst);
        let receipt = receipt();
        Ok(SandboxSnapshot {
            instance_id: receipt.instance_id().clone(),
            state: soma::MachineState::Ready,
            backend: receipt.backend(),
            receipt,
            machine_lost: false,
            shut_down_by_guest: false,
        })
    }

    fn execute(
        &mut self,
        request: ExecuteMachineRequest,
    ) -> Result<CommandOutcome, ManagedFailure> {
        // As the engine waits for the turn at a machine.
        while self.0.turn_held.load(Ordering::SeqCst) {
            if request.caller().is_some_and(soma::FileCaller::is_gone) {
                return Err(ManagedFailure::Backend(
                    soma::BackendFailureKind::MachineBusy,
                ));
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        self.0.executes.fetch_add(1, Ordering::SeqCst);
        let receipt = receipt();
        Ok(CommandOutcome {
            instance_id: receipt.instance_id().clone(),
            status: TerminalStatus::Exited { code: 0 },
            stdout: b"v22.23.2\n".to_vec(),
            stderr: Vec::new(),
            receipt,
        })
    }

    fn file(&mut self, request: FileMachineRequest) -> Result<FileOutcome, ManagedFailure> {
        let gate = self.0.file_gate.lock().expect("gate").take();
        if let Some(gate) = gate {
            let _released = gate.recv();
        }
        let operation = request.operation().clone();
        let offset = match &operation {
            soma::FileOperation::WriteRange { offset, .. } => *offset,
            _ => 0,
        };
        // As the engine waits for the turn at a machine.
        while self.0.is_busy_at(offset) {
            if request.caller().is_some_and(soma::FileCaller::is_gone) {
                return Err(ManagedFailure::Backend(
                    soma::BackendFailureKind::MachineBusy,
                ));
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let answer = crate::files::answer(&self.0, &operation)?;
        Ok(FileOutcome {
            instance_id: receipt().instance_id().clone(),
            operation: operation.name(),
            answer,
        })
    }

    fn terminal(&mut self, _: PtyMachineRequest) -> Result<TerminalOutcome, ManagedFailure> {
        unreachable!("the runner never opens terminals")
    }

    fn list(&mut self) -> Result<soma::MachineListing, ManagedFailure> {
        Ok(soma::MachineListing::default())
    }

    fn terminal_census(&mut self) -> Result<soma::TerminalCensus, ManagedFailure> {
        unreachable!("the runner never releases records; the record sweep does")
    }

    fn release(
        &mut self,
        _instance_id: &soma::InstanceId,
    ) -> Result<soma::MachineRelease, ManagedFailure> {
        unreachable!("the runner never releases records; the record sweep does")
    }

    fn stop(&mut self, _: StopMachineRequest) -> Result<LifecycleOutcome, ManagedFailure> {
        unreachable!("the runner never stops")
    }

    fn destroy(&mut self, _: DestroyMachineRequest) -> Result<LifecycleOutcome, ManagedFailure> {
        self.0.destroys.fetch_add(1, Ordering::SeqCst);
        let gate = self.0.destroy_gate.lock().expect("gate").take();
        if let Some(gate) = gate {
            // A test that ends without letting it go drops the sender, which ends the wait.
            let _released = gate.recv();
        }
        let receipt = receipt();
        Ok(LifecycleOutcome {
            instance_id: receipt.instance_id().clone(),
            receipt,
        })
    }
}

impl SandboxStorage for FakeFacade {}

pub(crate) fn opener(engine: &Arc<Engine>) -> FacadeOpener {
    let engine = Arc::clone(engine);
    Arc::new(move || Ok(Box::new(FakeFacade(Arc::clone(&engine))) as Box<dyn SandboxFacade>))
}

/// The guest's service as the broker's connected socket reaches it: speaks first, then echoes
/// until told to `quit`.
#[cfg(unix)]
fn echo_guest(port: u16) -> std::os::unix::net::UnixStream {
    use std::io::{Read, Write};
    let (service, guest) = std::os::unix::net::UnixStream::pair().expect("a socket pair");
    std::thread::spawn(move || {
        let mut guest = guest;
        if guest
            .write_all(format!("guest port {port} ready\n").as_bytes())
            .is_err()
        {
            return;
        }
        let mut buffer = [0_u8; 4096];
        loop {
            match guest.read(&mut buffer) {
                Ok(0) | Err(_) => return,
                Ok(read) => {
                    if buffer[..read].starts_with(b"quit")
                        || guest.write_all(&buffer[..read]).is_err()
                    {
                        return;
                    }
                }
            }
        }
    });
    service
}
