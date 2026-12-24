//! The flow double's facade implementation.
//!
//! It lives apart from the double's fields so the tests stay inside the source budget; a child
//! module may read them, so the split costs nothing but a `use`.

#[allow(
    clippy::wildcard_imports,
    reason = "this module is its parent's body moved wholesale; naming every import would obscure it"
)]
use super::*;

/// Chunks for one streaming command and the gate between its first chunk and the rest.
pub(in crate::runner::service) struct StreamScript {
    pub(in crate::runner::service) chunks: Vec<(soma::OutputChannel, Vec<u8>)>,
    pub(in crate::runner::service) gate: std::sync::mpsc::Receiver<()>,
}

impl Fake {
    /// Waits as a call does that asks a machine's host while it is busy with a command.
    fn ask_host(&self) {
        std::thread::sleep(*self.0.host_delay.lock().expect("delay"));
    }
}

fn lifecycle() -> LifecycleOutcome {
    let receipt: ExecutionReceipt = serde_json::from_str(RECEIPT).expect("receipt");
    LifecycleOutcome {
        instance_id: receipt.instance_id().clone(),
        receipt,
    }
}

impl SandboxFacade for Fake {
    fn hosts_addressable_sandboxes(&self) -> bool {
        true
    }

    fn launch(&mut self, _: LaunchMachineRequest) -> Result<LifecycleOutcome, ManagedFailure> {
        self.0.launches.fetch_add(1, Ordering::SeqCst);
        self.0.hold_launch();
        if let Some(kind) = self.0.launch_refusal.lock().expect("refusal").take() {
            return Err(ManagedFailure::Backend(kind));
        }
        Ok(lifecycle())
    }

    fn set_egress(
        &mut self,
        instance: &soma::InstanceId,
        request: soma_local::EgressSetRequest,
    ) -> Result<soma_local::EgressSetOutcome, soma_local::EgressSetFailure> {
        self.0.egress_calls.lock().expect("calls").push(request);
        self.0.ask_egress_host(instance);
        self.ask_host();
        match self.0.egress_script.lock().expect("script").pop_front() {
            Some(scripted) => scripted,
            None => Ok(soma_local::EgressSetOutcome {
                open: request.open,
                dns: request.dns,
                changed: true,
            }),
        }
    }

    fn restore_owner(
        &mut self,
        instance: &soma::InstanceId,
    ) -> Result<Option<soma::MachineName>, ManagedFailure> {
        Ok(self
            .0
            .listed
            .lock()
            .expect("listed")
            .iter()
            .find(|listed| listed.instance_id() == instance)
            .and_then(|listed| listed.name().cloned()))
    }

    fn recorded_shape(
        &mut self,
        _: &soma::InstanceId,
    ) -> Result<Option<soma::MachineShape>, ManagedFailure> {
        Ok(self.0.recorded_shape.lock().expect("shape").clone())
    }

    fn restore(
        &mut self,
        request: LaunchMachineRequest,
        _: &soma::OperationId,
    ) -> Result<LifecycleOutcome, ManagedFailure> {
        self.0.hold_launch();
        self.0
            .restore_names
            .lock()
            .expect("restore names")
            .push(request.machine_name().cloned());
        self.0.restored.lock().expect("restored").push(request);
        Ok(lifecycle())
    }

    fn inspect(
        &mut self,
        request: InspectMachineRequest,
    ) -> Result<SandboxSnapshot, ManagedFailure> {
        self.ask_host();
        Ok(self.0.fake_inspect(&request, lifecycle().receipt))
    }

    fn pause(&mut self, instance_id: &soma::InstanceId) -> Result<(), soma_local::PauseFailure> {
        self.ask_host();
        self.0.fake_pause(instance_id, true)
    }

    fn resume(&mut self, instance_id: &soma::InstanceId) -> Result<(), soma_local::ResumeFailure> {
        self.ask_host();
        self.0.fake_pause(instance_id, false)
    }

    fn fork(
        &mut self,
        request: LaunchMachineRequest,
        source: &soma::InstanceId,
        checkpoint: &soma::OperationId,
    ) -> Result<LifecycleOutcome, ManagedFailure> {
        self.0.fake_fork(&request, source, checkpoint, lifecycle())
    }

    fn execute(&mut self, _: ExecuteMachineRequest) -> Result<CommandOutcome, ManagedFailure> {
        self.0.execs.fetch_add(1, Ordering::SeqCst);
        std::thread::sleep(*self.0.exec_delay.lock().expect("delay"));
        if let Some(kind) = self.0.exec_refusal.lock().expect("refusal").take() {
            return Err(ManagedFailure::Backend(kind));
        }
        let outcome = lifecycle();
        let status = self
            .0
            .exec_status
            .lock()
            .expect("status")
            .take()
            .unwrap_or(TerminalStatus::Exited { code: 3 });
        Ok(CommandOutcome {
            instance_id: outcome.instance_id,
            status,
            stdout: Vec::new(),
            stderr: b"no".to_vec(),
            receipt: outcome.receipt,
        })
    }

    fn execute_streaming(
        &mut self,
        request: ExecuteMachineRequest,
        sink: soma::OutputSink<'_>,
    ) -> Result<CommandOutcome, ManagedFailure> {
        let script = self.0.stream_script.lock().expect("script").take();
        let Some(script) = script else {
            // Unscripted commands behave as they always did: run, then replay what was retained.
            let outcome = self.execute(request)?;
            soma::ObservedOutput::new(
                outcome.stdout.clone(),
                outcome.stdout.len() as u64,
                outcome.stderr.clone(),
                outcome.stderr.len() as u64,
            )
            .replay(sink);
            return Ok(outcome);
        };
        self.0.execs.fetch_add(1, Ordering::SeqCst);
        for (index, (channel, bytes)) in script.chunks.iter().enumerate() {
            if index == 1 {
                let _ = script.gate.recv();
            }
            sink(*channel, bytes);
        }
        let outcome = lifecycle();
        Ok(CommandOutcome {
            instance_id: outcome.instance_id,
            status: TerminalStatus::Exited { code: 0 },
            stdout: Vec::new(),
            stderr: Vec::new(),
            receipt: outcome.receipt,
        })
    }

    fn file(&mut self, request: FileMachineRequest) -> Result<FileOutcome, ManagedFailure> {
        use crate::runner::files::guest::GuestFiles as _;
        std::thread::sleep(*self.0.file_delay.lock().expect("delay"));
        let operation = request.operation().clone();
        let name = operation.name();
        let answer = self.0.guest.lock().expect("guest").perform(operation)?;
        Ok(FileOutcome {
            instance_id: lifecycle().instance_id,
            operation: name,
            answer,
        })
    }

    fn terminal(&mut self, request: PtyMachineRequest) -> Result<TerminalOutcome, ManagedFailure> {
        if self.0.terminal_silent.load(Ordering::SeqCst) {
            if let soma::PtyOperation::Read { wait_millis } = request.operation() {
                std::thread::sleep(Duration::from_millis(u64::from(*wait_millis)));
            }
            return Ok(TerminalOutcome {
                instance_id: lifecycle().instance_id,
                operation: "read",
                answer: soma::PtyAnswer::Output {
                    bytes: Vec::new(),
                    end: false,
                },
            });
        }
        std::thread::sleep(*self.0.terminal_delay.lock().expect("delay"));
        Ok(TerminalOutcome {
            instance_id: lifecycle().instance_id,
            operation: "read",
            answer: soma::PtyAnswer::Output {
                bytes: b"$ ".to_vec(),
                end: false,
            },
        })
    }

    fn list(&mut self) -> Result<soma::MachineListing, ManagedFailure> {
        if self.0.unlistable.load(Ordering::SeqCst) {
            return Err(ManagedFailure::StateStore(
                soma::StateStoreFailureKind::Unavailable,
            ));
        }
        Ok(soma::MachineListing::new(
            self.0.listed.lock().expect("listed").clone(),
        ))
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
        unreachable!("not a runner route")
    }

    fn destroy(&mut self, _: DestroyMachineRequest) -> Result<LifecycleOutcome, ManagedFailure> {
        if self.0.holds_destroy() {
            return Err(ManagedFailure::StateStore(
                soma::StateStoreFailureKind::Conflict,
            ));
        }
        self.0.destroys.fetch_add(1, Ordering::SeqCst);
        Ok(lifecycle())
    }
}

/// A storage facade that overrides nothing.
struct Inherited;

impl SandboxStorage for Inherited {}

impl SandboxStorage for Fake {
    fn termination_interrupted(&mut self, _: &soma::InstanceId) -> Result<bool, ManagedFailure> {
        Ok(!self.0.ending_elsewhere.load(Ordering::SeqCst))
    }

    fn checkpoint(
        &mut self,
        instance: &soma::InstanceId,
        operation: &soma::OperationId,
    ) -> Result<soma_local::CheckpointReceipt, soma_local::CheckpointFailure> {
        self.ask_host();
        self.0.fake_checkpoint(instance, operation)
    }

    fn checkpoints(
        &mut self,
        instance: &soma::InstanceId,
    ) -> Result<Vec<soma_local::CheckpointReceipt>, soma_local::CheckpointFailure> {
        if self.0.checkpoints_unlisted.load(Ordering::SeqCst) {
            // The trait's own body, as an implementor that does not override it inherits it.
            return Inherited.checkpoints(instance);
        }
        Ok(self.0.fake_checkpoints(instance))
    }

    fn discard_checkpoint(
        &mut self,
        instance: &soma::InstanceId,
        checkpoint: &soma::OperationId,
        state_digest: &soma::GenerationId,
    ) -> Result<(), soma_local::CheckpointFailure> {
        self.0
            .fake_discard_checkpoint(instance, checkpoint, state_digest)
    }
}
