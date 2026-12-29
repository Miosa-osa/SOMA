//! The facade the route tests drive, as one implementation of the interface.
//!
//! It lives apart from the double's fields so the double stays inside the source budget; a child
//! module may read them, so the split costs nothing but a `use`.

use super::*;

/// What a call waits for, given who asked for it.
pub type Waits = Box<dyn FnOnce(Option<&soma::FileCaller>) + Send>;

impl SandboxFacade for FakeFacade {
    fn hosts_addressable_sandboxes(&self) -> bool {
        self.hosts_addressable_sandboxes
    }

    fn holds_egress_windows(&self) -> bool {
        self.egress.windows == egress::Windows::Possible
    }

    fn resize(
        &mut self,
        _instance_id: &soma::InstanceId,
        request: soma_api::ResizeRequest,
    ) -> Result<soma_api::ResizeOutcome, soma_api::ResizeFailure> {
        self.calls.push(Call::Resize(request));
        if let Some(meanwhile) = self.resize_meanwhile.take() {
            meanwhile();
        }
        match (&self.mode, &self.resize_outcome) {
            (Mode::NotFound, _) => Err(soma_api::ResizeFailure::NotFound),
            _ if self.stopped => Err(soma_api::ResizeFailure::NotFound),
            (_, Some(outcome)) => Ok(outcome.clone()),
            (_, None) => Err(soma_api::ResizeFailure::Unavailable),
        }
    }

    #[cfg(unix)]
    fn tunnel(
        &mut self,
        _instance_id: &soma::InstanceId,
        port: u16,
    ) -> Result<std::os::unix::net::UnixStream, TunnelFailure> {
        self.calls.push(Call::Tunnel(port));
        self.tunnel_failure
            .map_or_else(|| Ok(echo_guest(port)), Err)
    }

    fn set_egress(
        &mut self,
        instance_id: &soma::InstanceId,
        request: soma_local::EgressSetRequest,
    ) -> Result<soma_local::EgressSetOutcome, soma_local::EgressSetFailure> {
        self.egress.set(instance_id, request)
    }

    fn launch(
        &mut self,
        request: LaunchMachineRequest,
    ) -> Result<LifecycleOutcome, ManagedFailure> {
        self.launched_volume = request.volume().cloned();
        self.launched_keep_alive = request.keep_alive();
        self.launched_cpu_tier = request.cpu_tier();
        self.egress.windowed = request.windowed_egress();
        if self.swept_while_launching {
            soma_api::retention::TerminalRecords::release(self, request.instance_id())
                .expect("the sweep reads the record");
            soma_api::retention::TerminalRecords::reconcile_owners(self, &mut None);
        }
        if let Some(meanwhile) = self.launch_meanwhile.take()
            && let Some(failure) = meanwhile()
        {
            return Err(failure);
        }
        let mut outcome = self.lifecycle(Call::Launch)?;
        if let Some(receipt) = &self.egress.launch_receipt {
            outcome.receipt = receipt.clone();
        }
        Ok(outcome)
    }

    fn pause(&mut self, _instance: &soma::InstanceId) -> Result<(), soma_local::PauseFailure> {
        Err(match self.mode {
            Mode::NotFound => soma_local::PauseFailure::NotFound,
            _ => soma_local::PauseFailure::Unavailable,
        })
    }

    fn resume(&mut self, instance: &soma::InstanceId) -> Result<(), soma_local::ResumeFailure> {
        self.pause(instance)
    }

    fn inspect(
        &mut self,
        _request: InspectMachineRequest,
    ) -> Result<SandboxSnapshot, ManagedFailure> {
        self.record(Call::Inspect)?;
        let receipt = receipt();
        Ok(SandboxSnapshot {
            instance_id: receipt.instance_id().clone(),
            state: if matches!(self.mode, Mode::Lost | Mode::ShutDownByGuest) {
                MachineState::Stopped
            } else {
                MachineState::Ready
            },
            backend: receipt.backend(),
            receipt,
            machine_lost: matches!(self.mode, Mode::Lost | Mode::ShutDownByGuest),
            shut_down_by_guest: self.mode == Mode::ShutDownByGuest,
        })
    }

    fn execute(
        &mut self,
        request: ExecuteMachineRequest,
    ) -> Result<CommandOutcome, ManagedFailure> {
        self.record(Call::Execute)?;
        if let Some(failure) = self.command_failure.take() {
            return Err(failure);
        }
        if let Some(running) = self.command_running.take() {
            running(request.caller());
        }
        self.last_stdin = request.command().context().stdin().to_vec();
        self.last_environment = request.command().context().environment().to_vec();
        let receipt = receipt();
        Ok(CommandOutcome {
            instance_id: receipt.instance_id().clone(),
            status: *receipt.terminal_status(),
            stdout: b"v22.23.2\n".to_vec(),
            stderr: Vec::new(),
            receipt,
        })
    }

    fn file(&mut self, request: FileMachineRequest) -> Result<FileOutcome, ManagedFailure> {
        self.record(Call::File)?;
        if let Some(running) = self.command_running.take() {
            running(request.caller());
        }
        // As the engine gives up a call that had to wait.
        if request.caller().is_some_and(soma::FileCaller::is_gone) {
            return Err(ManagedFailure::Backend(
                soma::BackendFailureKind::MachineBusy,
            ));
        }
        let operation = request.operation().clone();
        let answer = answer_for(&mut self.files, &operation);
        Ok(FileOutcome {
            instance_id: soma::InstanceId::new(FIXTURE_INSTANCE_ID)
                .expect("the fixture instance id is canonical"),
            operation: operation.name(),
            answer,
        })
    }

    fn terminal(&mut self, request: PtyMachineRequest) -> Result<TerminalOutcome, ManagedFailure> {
        if self.terminal == TerminalMode::TurnHeld && request.turn_wait().is_some() {
            return Err(ManagedFailure::StateStore(
                soma::StateStoreFailureKind::Conflict,
            ));
        }
        self.record(Call::Terminal)?;
        let operation = request.operation().clone();
        if let (TerminalMode::Silent, soma::PtyOperation::Read { wait_millis }) =
            (self.terminal, &operation)
        {
            std::thread::sleep(std::time::Duration::from_millis(u64::from(*wait_millis)));
        }
        let answer = terminal::answer_for(&mut self.session, &operation);
        Ok(TerminalOutcome {
            instance_id: soma::InstanceId::new(FIXTURE_INSTANCE_ID)
                .expect("the fixture instance id is canonical"),
            operation: operation.name(),
            answer,
        })
    }

    fn list(&mut self) -> Result<soma::MachineListing, ManagedFailure> {
        self.record(Call::List)?;
        Ok(soma::MachineListing::with_unreadable(
            self.sandboxes.clone(),
            self.unreadable.clone(),
        ))
    }

    /// One record is read, so this is no listing.
    fn has_record(&mut self, instance_id: &soma::InstanceId) -> Result<bool, ManagedFailure> {
        let listed = self.sandboxes.iter().map(SandboxEntry::instance_id);
        let unreadable = self
            .unreadable
            .iter()
            .map(soma::UnreadableRecord::instance_id);
        let mut here = listed.chain(unreadable).chain(&self.ended);
        Ok(here.any(|id| id == instance_id))
    }

    fn terminal_census(&mut self) -> Result<soma::TerminalCensus, ManagedFailure> {
        Ok(soma::TerminalCensus::new(
            self.ended.len(),
            self.ended.clone(),
        ))
    }

    fn release(
        &mut self,
        instance_id: &soma::InstanceId,
    ) -> Result<soma::MachineRelease, ManagedFailure> {
        self.ended.retain(|ended| ended != instance_id);
        Ok(soma::MachineRelease::Released)
    }

    fn stop(&mut self, _request: StopMachineRequest) -> Result<LifecycleOutcome, ManagedFailure> {
        if let Some(failure) = self.stop_failure.take() {
            return Err(failure);
        }
        self.lifecycle(Call::Stop)
    }

    fn destroy(
        &mut self,
        _request: DestroyMachineRequest,
    ) -> Result<LifecycleOutcome, ManagedFailure> {
        self.lifecycle(Call::Destroy)
    }

    fn capacity(&mut self) -> Option<soma_local::capacity::HostCapacity> {
        self.host_capacity.clone()
    }

    fn restore_owner(
        &mut self,
        _instance: &soma::InstanceId,
    ) -> Result<Option<soma::MachineName>, ManagedFailure> {
        Ok(self.checkpoints.recorded_name.clone())
    }

    fn recorded_shape(
        &mut self,
        _instance: &soma::InstanceId,
    ) -> Result<Option<soma::MachineShape>, ManagedFailure> {
        Ok(self.checkpoints.recorded_shape.clone())
    }

    fn fork(
        &mut self,
        request: LaunchMachineRequest,
        _source: &soma::InstanceId,
        _checkpoint: &soma::OperationId,
    ) -> Result<LifecycleOutcome, ManagedFailure> {
        if let Some(volume) = self.checkpoints.forked_volume.clone() {
            let state = "attached";
            self.owned = Some(soma_api::volumes::OwnedVolume { volume, state });
        }
        self.launch(request)
    }

    fn restore(
        &mut self,
        request: LaunchMachineRequest,
        _checkpoint: &soma::OperationId,
    ) -> Result<LifecycleOutcome, ManagedFailure> {
        let instance_id = request.instance_id().clone();
        self.checkpoints.restored.push(request);
        let restored = self.lifecycle(Call::Launch)?;
        Ok(LifecycleOutcome {
            instance_id,
            ..restored
        })
    }
}
