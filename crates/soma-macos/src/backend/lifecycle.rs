use std::ffi::OsString;

use crate::{
    BackendError, CommandFailure, CommandFailureReason, ControlLimits, ControlReceipt,
    CreateMachine, CreatedMachine, InspectedMachine, InstanceId, Operation, StopOptions,
};

use super::{
    MacOsBackend,
    network::append_network,
    ownership::{LAUNCH_LABEL, nothing_was_made},
};

impl MacOsBackend {
    /// Creates a stopped OCI-backed virtual machine with a caller-selected init command.
    ///
    /// # Errors
    ///
    /// Returns a typed command or cleanup failure.
    pub fn create(&self, request: &CreateMachine) -> Result<CreatedMachine, BackendError> {
        self.ensure_host()?;
        let output = self.commands.execute_control(
            Operation::Create,
            create_arguments(request),
            request.limits(),
        );
        match output {
            Ok(output) if output.status().is_success() => Ok(CreatedMachine::new(
                request.instance_id().clone(),
                request.instance_id().container_name(),
            )),
            Ok(output) => {
                let primary = CommandFailure::new(
                    Operation::Create,
                    CommandFailureReason::Status(output.status()),
                );
                self.failed_create(request, primary)
            }
            Err(primary) => self.failed_create(request, primary),
        }
    }

    /// Starts a previously created machine.
    ///
    /// # Errors
    ///
    /// Returns a typed error when the runtime cannot prove a successful start.
    pub fn start(
        &self,
        instance_id: InstanceId,
        limits: ControlLimits,
    ) -> Result<ControlReceipt, BackendError> {
        self.control(
            instance_id,
            Operation::Start,
            vec![OsString::from("start")],
            limits,
        )
    }

    /// Gracefully stops a running machine using the requested grace period.
    ///
    /// # Errors
    ///
    /// Returns a typed error when the runtime cannot prove a successful stop.
    pub fn stop(
        &self,
        instance_id: InstanceId,
        options: StopOptions,
    ) -> Result<ControlReceipt, BackendError> {
        self.control(
            instance_id,
            Operation::Stop,
            vec![
                OsString::from("stop"),
                OsString::from("--time"),
                OsString::from(options.grace_seconds().to_string()),
            ],
            options.limits(),
        )
    }

    /// Force-deletes a machine and all runtime state owned by its deterministic name.
    ///
    /// # Errors
    ///
    /// Returns a typed error when absence cannot be proven by a successful delete.
    pub fn delete(
        &self,
        instance_id: InstanceId,
        limits: ControlLimits,
    ) -> Result<ControlReceipt, BackendError> {
        self.control(
            instance_id,
            Operation::Delete,
            vec![OsString::from("delete"), OsString::from("--force")],
            limits,
        )
    }

    /// Returns the runtime's bounded JSON inspection document.
    ///
    /// # Errors
    ///
    /// Returns a typed error for command failure or invalid JSON.
    pub fn inspect(
        &self,
        instance_id: InstanceId,
        _limits: ControlLimits,
    ) -> Result<InspectedMachine, BackendError> {
        self.ensure_host()?;
        let inspection = self
            .inspect_owned(&instance_id)
            .map_err(BackendError::command)?;
        Ok(InspectedMachine::new(
            instance_id,
            inspection.document,
            inspection.resources,
            inspection.network,
        ))
    }

    fn control(
        &self,
        instance_id: InstanceId,
        operation: Operation,
        mut arguments: Vec<OsString>,
        limits: ControlLimits,
    ) -> Result<ControlReceipt, BackendError> {
        self.ensure_host()?;
        self.inspect_owned(&instance_id)
            .map_err(BackendError::command)?;
        arguments.push(OsString::from(instance_id.container_name()));
        let output = self
            .commands
            .execute_control(operation, arguments, limits)
            .map_err(BackendError::command)?;
        require_success(operation, output.status())?;
        Ok(ControlReceipt::new(instance_id, operation))
    }

    fn failed_create(
        &self,
        request: &CreateMachine,
        primary: CommandFailure,
    ) -> Result<CreatedMachine, BackendError> {
        let instance_id = request.instance_id();
        if let Some(mark) = request.launch()
            && let Ok(found) = self.inspect_owned(instance_id)
            && found.launch() != Some(mark)
        {
            return Err(BackendError::InstanceInUse {
                instance_id: instance_id.clone(),
            });
        }
        match self.force_delete_owned(instance_id) {
            Ok(_) => Err(BackendError::command(primary)),
            Err(cleanup) if nothing_was_made(primary.reason(), cleanup) => {
                Err(BackendError::command(primary))
            }
            Err(cleanup) => Err(BackendError::CleanupFailed {
                instance_id: instance_id.clone(),
                primary_failed: true,
                cleanup,
            }),
        }
    }
}

fn create_arguments(request: &CreateMachine) -> Vec<OsString> {
    let shape = request.shape();
    let mut arguments = vec![
        OsString::from("create"),
        OsString::from("--name"),
        OsString::from(request.instance_id().container_name()),
        OsString::from("--label"),
        OsString::from(request.instance_id().ownership_label()),
    ];
    if let Some(mark) = request.launch() {
        arguments.push(OsString::from("--label"));
        arguments.push(OsString::from(format!("{LAUNCH_LABEL}={mark}")));
    }
    arguments.extend([
        OsString::from("--cpus"),
        OsString::from(shape.vcpus().to_string()),
        OsString::from("--memory"),
        OsString::from(format!("{}M", shape.memory_mebibytes())),
    ]);
    append_network(&mut arguments, request.network());
    arguments.extend([
        OsString::from("--entrypoint"),
        OsString::from(request.init_command().program()),
        OsString::from(request.image().as_str()),
    ]);
    arguments.extend(
        request
            .init_command()
            .arguments()
            .iter()
            .map(OsString::from),
    );
    arguments
}

fn require_success(
    operation: Operation,
    status: crate::ExecutionStatus,
) -> Result<(), BackendError> {
    if status.is_success() {
        Ok(())
    } else {
        Err(BackendError::command(CommandFailure::new(
            operation,
            CommandFailureReason::Status(status),
        )))
    }
}
