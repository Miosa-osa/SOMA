use crate::{
    DeliveredHostLaunchMaterial, GuestCommand, GuestMessage, HostMessage, OperationId,
    SessionBinding,
};

use super::{
    channel::{AuthChannel, channel_failure},
    deadline,
    error::{ControlError, ControlFailureClass, ControlStage},
    exchange::OutputAccounting,
    host_connect,
    io::HostControlIo,
    operation_ledger::OperationLedger,
    outcome::{ExecuteOutcome, OutputSource},
};

mod admission;
mod bulk;
mod end;
mod file;
mod hold;
mod network;
mod operation;
mod pty;
mod ranged;
mod secret;
mod whole_file;

use operation::fresh_operation;

pub use hold::{Owed, OwedAnswer};
pub use secret::{SecretPlacement, SecretStage};

mod extra_volume;
mod workspace;

pub use ranged::{GUEST_API_PROBE_PREFIX, GuestApi, MAX_PROBE_NONCE_BYTES, RangeRead, RangeWrite};
pub use whole_file::{WholeFileRead, WholeFileWrite};

/// Host owner of one authenticated pre-repair guest-control session.
pub struct HostControl<I: HostControlIo> {
    channel: AuthChannel<I>,
    binding: SessionBinding,
    launch_operation: OperationId,
    operations: OperationLedger,
}

/// Host owner after authenticated repair, repair commit, and the fixed self-probe succeed.
pub struct RepairedHostControl<I: HostControlIo> {
    channel: AuthChannel<I>,
    binding: SessionBinding,
    operations: OperationLedger,
    /// What the guest answered to the API level probe, once this session has asked.
    api: Option<GuestApi>,
}

impl<I: HostControlIo> HostControl<I> {
    /// Completes both handshake messages over the owned byte transport.
    ///
    /// # Errors
    ///
    /// Returns a redacted Handshake error after poisoning the transport exactly once.
    pub fn connect(material: DeliveredHostLaunchMaterial, io: I) -> Result<Self, ControlError> {
        let (channel, binding, launch_operation) = host_connect::connect(material, io)?;
        Ok(Self {
            channel,
            binding,
            launch_operation,
            operations: OperationLedger::new(launch_operation),
        })
    }

    /// Commits authenticated repair, which is the whole of the readiness transition.
    ///
    /// The guest's `RepairComplete` is authenticated under this Instance's own session, so it
    /// proves the same thing a command round trip would have proved about who is answering,
    /// and it proves it without one.
    ///
    /// # Errors
    ///
    /// Returns a redacted Repair error after poisoning the transport exactly once.
    pub fn prepare(mut self) -> Result<RepairedHostControl<I>, ControlError> {
        let repair_deadline = deadline::repair();
        let request = HostMessage::prepare(self.launch_operation);
        if let Err(failure) = self.channel.send_host(&request, repair_deadline) {
            return Err(channel_failure(
                &mut self.channel,
                ControlStage::Repair,
                failure,
            ));
        }
        let repair = match self.channel.receive_guest(repair_deadline) {
            Ok(message) => message,
            Err(failure) => {
                return Err(channel_failure(
                    &mut self.channel,
                    ControlStage::Repair,
                    failure,
                ));
            }
        };
        match repair {
            GuestMessage::RepairComplete { operation } if operation == self.launch_operation => {}
            GuestMessage::RepairComplete { .. } => {
                return Err(self
                    .channel
                    .fail(ControlStage::Repair, ControlFailureClass::Protocol));
            }
            _ => {
                return Err(self
                    .channel
                    .fail(ControlStage::Repair, ControlFailureClass::Lifecycle));
            }
        }
        if self.channel.io.commit_repair(repair_deadline).is_err() {
            return Err(self
                .channel
                .fail(ControlStage::Repair, ControlFailureClass::Io));
        }
        Ok(RepairedHostControl {
            channel: self.channel,
            binding: self.binding,
            operations: self.operations,
            api: None,
        })
    }
}

impl<I: HostControlIo> RepairedHostControl<I> {
    /// Executes one operation and returns the only reusable repaired owner on success.
    ///
    /// # Errors
    ///
    /// Returns a redacted Execute error after poisoning the transport exactly once.
    pub fn execute(
        self,
        operation: OperationId,
        command: GuestCommand,
    ) -> Result<(Self, ExecuteOutcome), ControlError> {
        self.execute_streaming(operation, command, |_, _| {})
    }

    /// Executes one operation like [`Self::execute`], and hands every authenticated output chunk
    /// to `on_output` as it arrives instead of only after the command ends.
    ///
    /// The chunk has already passed the output allowance, so the callback never sees more bytes
    /// than the command was allowed. The outcome still carries the complete retained output and
    /// was checked against the guest's terminal counts exactly as `execute` checks it, so a
    /// streaming caller and a buffering caller observe the same command.
    ///
    /// The callback runs on the thread driving the exchange, between two authenticated reads.
    /// It must not block: the guest agent is waiting on the transport, and the exchange's
    /// deadline keeps running while the callback does.
    ///
    /// A command that [`GuestCommand::needs_long_arguments`] ends the session of a guest below
    /// API level 3 on arrival. So this session must already have learned, with
    /// [`Self::ensure_guest_api`], that the guest [`GuestApi::has_long_arguments`]; a caller that
    /// sends one without asking is a host bug, failed here as a lifecycle violation before a byte
    /// is sent.
    ///
    /// # Errors
    ///
    /// Returns a redacted Execute error after poisoning the transport exactly once.
    pub fn execute_streaming(
        mut self,
        operation: OperationId,
        command: GuestCommand,
        mut on_output: impl FnMut(OutputSource, &[u8]),
    ) -> Result<(Self, ExecuteOutcome), ControlError> {
        let unasked =
            command.needs_long_arguments() && !self.api.is_some_and(GuestApi::has_long_arguments);
        if unasked || !self.operations.reserve(operation) {
            return Err(self
                .channel
                .fail(ControlStage::Execute, ControlFailureClass::Lifecycle));
        }
        let allowance = command.output_bytes();
        let deadline = deadline::execute(&command);
        if let Err(failure) = self
            .channel
            .send_host(&HostMessage::execute(operation, command), deadline)
        {
            return Err(channel_failure(
                &mut self.channel,
                ControlStage::Execute,
                failure,
            ));
        }
        let mut accounting = OutputAccounting::new(allowance);
        let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
        loop {
            let response = match self.channel.receive_guest(deadline) {
                Ok(message) => message,
                Err(failure) => {
                    return Err(channel_failure(
                        &mut self.channel,
                        ControlStage::Execute,
                        failure,
                    ));
                }
            };
            if message_operation(&response) != operation {
                return Err(self
                    .channel
                    .fail(ControlStage::Execute, ControlFailureClass::Protocol));
            }
            match response {
                GuestMessage::Stdout { chunk, .. } => {
                    if accounting.push_stdout(&chunk).is_err() {
                        return Err(self
                            .channel
                            .fail(ControlStage::Execute, ControlFailureClass::Accounting));
                    }
                    stdout.extend_from_slice(chunk.as_bytes());
                    on_output(OutputSource::Stdout, chunk.as_bytes());
                }
                GuestMessage::Stderr { chunk, .. } => {
                    if accounting.push_stderr(&chunk).is_err() {
                        return Err(self
                            .channel
                            .fail(ControlStage::Execute, ControlFailureClass::Accounting));
                    }
                    stderr.extend_from_slice(chunk.as_bytes());
                    on_output(OutputSource::Stderr, chunk.as_bytes());
                }
                GuestMessage::Terminal { report, .. } => {
                    if accounting.validate(report).is_err() {
                        return Err(self
                            .channel
                            .fail(ControlStage::Execute, ControlFailureClass::Accounting));
                    }
                    let outcome = ExecuteOutcome::new(
                        report.status(),
                        stdout.into_boxed_slice(),
                        stderr.into_boxed_slice(),
                    );
                    return Ok((self, outcome));
                }
                GuestMessage::RepairComplete { .. }
                | GuestMessage::ShutdownAck { .. }
                | GuestMessage::SuspendAck { .. }
                | GuestMessage::FileOutcome { .. }
                | GuestMessage::WorkspaceOutcome { .. }
                | GuestMessage::HoldOutcome { .. }
                | GuestMessage::ExtraVolumeOutcome { .. }
                | GuestMessage::BulkCipherAck { .. }
                | GuestMessage::PtyOutcome { .. } => {
                    return Err(self
                        .channel
                        .fail(ControlStage::Execute, ControlFailureClass::Lifecycle));
                }
            }
        }
    }
}

fn message_operation(message: &GuestMessage) -> OperationId {
    match message {
        GuestMessage::RepairComplete { operation }
        | GuestMessage::Stdout { operation, .. }
        | GuestMessage::Stderr { operation, .. }
        | GuestMessage::Terminal { operation, .. }
        | GuestMessage::FileOutcome { operation, .. }
        | GuestMessage::WorkspaceOutcome { operation, .. }
        | GuestMessage::HoldOutcome { operation, .. }
        | GuestMessage::ExtraVolumeOutcome { operation, .. }
        | GuestMessage::BulkCipherAck { operation }
        | GuestMessage::PtyOutcome { operation, .. }
        | GuestMessage::ShutdownAck { operation }
        | GuestMessage::SuspendAck { operation } => *operation,
    }
}
