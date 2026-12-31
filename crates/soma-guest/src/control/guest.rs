use crate::{GuestMessage, GuestSessionMaterial, HostMessage, TerminalStatus};
use std::time::Instant;

use super::{
    channel::{AuthChannel, channel_failure},
    error::{ControlError, ControlFailureClass, ControlStage},
    exchange::output_chunk,
    guest_connect, guest_idle,
    guest_state::{GuestState, active_stage, receive_stage},
    io::ControlIo,
    operation_ledger::OperationLedger,
    request::GuestRequest,
};

/// Guest owner of one authenticated lifecycle and byte transport.
pub struct GuestControl<I: ControlIo> {
    pub(super) channel: AuthChannel<I>,
    pub(super) state: GuestState,
    pub(super) operations: OperationLedger,
}

impl<I: ControlIo> GuestControl<I> {
    /// Authenticates message one and writes message two before the caller deadline.
    ///
    /// # Errors
    ///
    /// Returns a redacted Handshake error after poisoning the transport exactly once.
    pub fn connect(
        material: GuestSessionMaterial,
        io: I,
        deadline: Instant,
    ) -> Result<Self, ControlError> {
        let (channel, launch_operation) = guest_connect::connect(material, io, deadline)?;
        Ok(Self {
            channel,
            state: GuestState::AwaitPrepare(launch_operation),
            operations: OperationLedger::new(launch_operation),
        })
    }

    /// Whether this session has upgraded to AES-256-GCM 512 KiB bulk framing.
    #[must_use]
    pub const fn is_bulk_cipher(&self) -> bool {
        self.channel.is_bulk()
    }

    /// Receives one lifecycle-valid request before the caller's absolute idle deadline.
    ///
    /// Handles in-band `HostMessage::BulkCipher` upgrades transparently when idle so the caller
    /// loop only observes workload requests.
    ///
    /// # Errors
    ///
    /// Returns a redacted lifecycle, protocol, authentication, or input/output error after poison.
    pub fn next_request(self, deadline: Instant) -> Result<(Self, GuestRequest), ControlError> {
        let Self {
            mut channel,
            state,
            mut operations,
        } = self;
        if !matches!(
            state,
            GuestState::AwaitPrepare(_) | GuestState::RepairedIdle
        ) {
            return Err(channel.fail(active_stage(&state), ControlFailureClass::Lifecycle));
        }
        loop {
            let request = match channel.receive_host(deadline) {
                Ok(request) => request,
                Err(failure) => {
                    return Err(channel_failure(
                        &mut channel,
                        receive_stage(&state),
                        failure,
                    ));
                }
            };
            match (&state, request) {
                (GuestState::AwaitPrepare(expected), HostMessage::Prepare { operation })
                    if operation == *expected =>
                {
                    return Ok((
                        Self {
                            channel,
                            state: GuestState::PrepareReporting(operation),
                            operations,
                        },
                        GuestRequest::Prepare { operation },
                    ));
                }
                (GuestState::AwaitPrepare(_), HostMessage::Prepare { .. }) => {
                    return Err(channel.fail(ControlStage::Repair, ControlFailureClass::Protocol));
                }
                // Every other message is one this state cannot serve, whether it names repair
                // work that is already done or ordinary work that repair has not admitted yet.
                (GuestState::AwaitPrepare(_), _) => {
                    return Err(channel.fail(ControlStage::Repair, ControlFailureClass::Lifecycle));
                }
                (GuestState::RepairedIdle, HostMessage::BulkCipher { operation, key }) => {
                    if channel.is_bulk() || !operations.reserve(operation) {
                        return Err(
                            channel.fail(ControlStage::File, ControlFailureClass::Lifecycle)
                        );
                    }
                    if let Err(failure) =
                        channel.send_guest(&GuestMessage::bulk_cipher_ack(operation), deadline)
                    {
                        return Err(channel_failure(&mut channel, ControlStage::File, failure));
                    }
                    if let Err(failure) = channel.activate_bulk(&key) {
                        return Err(channel_failure(&mut channel, ControlStage::File, failure));
                    }
                }
                (GuestState::RepairedIdle, request) => {
                    return guest_idle::accept(channel, operations, request);
                }
                _ => unreachable!("active states return before receiving"),
            }
        }
    }

    /// Reports Repair completion exactly once, by the caller deadline, and becomes idle.
    ///
    /// # Errors
    ///
    /// Returns a redacted Repair error after poisoning an illegal or failed report.
    pub fn repair_complete(self, deadline: Instant) -> Result<Self, ControlError> {
        let Self {
            mut channel,
            state,
            operations,
        } = self;
        let operation = match state {
            GuestState::PrepareReporting(operation) => operation,
            other => return Err(channel.fail(active_stage(&other), ControlFailureClass::Lifecycle)),
        };
        if let Err(failure) =
            channel.send_guest(&GuestMessage::repair_complete(operation), deadline)
        {
            return Err(channel_failure(&mut channel, ControlStage::Repair, failure));
        }
        Ok(Self {
            channel,
            state: GuestState::RepairedIdle,
            operations,
        })
    }

    /// Sends one bounded stdout chunk by the caller deadline and advances accounting.
    ///
    /// # Errors
    ///
    /// Returns a redacted Execute error after poisoning an invalid or failed output report.
    pub fn stdout(self, bytes: Vec<u8>, deadline: Instant) -> Result<Self, ControlError> {
        self.output(bytes, true, deadline)
    }

    /// Sends one bounded stderr chunk by the caller deadline and advances accounting.
    ///
    /// # Errors
    ///
    /// Returns a redacted Execute error after poisoning an invalid or failed output report.
    pub fn stderr(self, bytes: Vec<u8>, deadline: Instant) -> Result<Self, ControlError> {
        self.output(bytes, false, deadline)
    }

    /// Sends the exact counted terminal result by the caller deadline and returns to idle.
    ///
    /// # Errors
    ///
    /// Returns a redacted Execute error after poisoning an invalid or failed terminal.
    pub fn terminal(self, status: TerminalStatus, deadline: Instant) -> Result<Self, ControlError> {
        let Self {
            mut channel,
            state,
            operations,
        } = self;
        let (exchange, stage) = match state {
            GuestState::ExecuteStreaming(exchange) => (exchange, ControlStage::Execute),
            other => return Err(channel.fail(active_stage(&other), ControlFailureClass::Lifecycle)),
        };
        let Ok(report) = exchange.accounting.report(status) else {
            return Err(channel.fail(stage, ControlFailureClass::Accounting));
        };
        if let Err(failure) = channel.send_guest(
            &GuestMessage::terminal(exchange.operation, report),
            deadline,
        ) {
            return Err(channel_failure(&mut channel, stage, failure));
        }
        Ok(Self {
            channel,
            state: GuestState::RepairedIdle,
            operations,
        })
    }

    /// Sends one exact Shutdown acknowledgement by the caller deadline and consumes the owner.
    ///
    /// # Errors
    ///
    /// Returns a redacted Shutdown error after poisoning an illegal or failed acknowledgement.
    pub fn shutdown_ack(self, deadline: Instant) -> Result<(), ControlError> {
        let Self {
            mut channel,
            state,
            operations: _,
        } = self;
        let operation = match state {
            GuestState::ShutdownPending(operation) => operation,
            other => return Err(channel.fail(active_stage(&other), ControlFailureClass::Lifecycle)),
        };
        if let Err(failure) = channel.send_guest(&GuestMessage::shutdown_ack(operation), deadline) {
            return Err(channel_failure(
                &mut channel,
                ControlStage::Shutdown,
                failure,
            ));
        }
        Ok(())
    }

    /// Sends one exact Suspend acknowledgement and consumes the owner, retiring the session.
    ///
    /// Dropping the owner drops the Noise transport state with it, so nothing this session could
    /// authenticate survives into the suspended machine's memory as usable authority.
    ///
    /// # Errors
    ///
    /// Returns a redacted Suspend error after poisoning an illegal or failed acknowledgement.
    pub fn suspend_ack(self, deadline: Instant) -> Result<(), ControlError> {
        let Self {
            mut channel,
            state,
            operations: _,
        } = self;
        let operation = match state {
            GuestState::SuspendPending(operation) => operation,
            other => return Err(channel.fail(active_stage(&other), ControlFailureClass::Lifecycle)),
        };
        if let Err(failure) = channel.send_guest(&GuestMessage::suspend_ack(operation), deadline) {
            return Err(channel_failure(
                &mut channel,
                ControlStage::Suspend,
                failure,
            ));
        }
        Ok(())
    }

    fn output(self, bytes: Vec<u8>, stdout: bool, deadline: Instant) -> Result<Self, ControlError> {
        let Self {
            mut channel,
            state,
            operations,
        } = self;
        let mut exchange = match state {
            GuestState::ExecuteStreaming(exchange) => exchange,
            other => return Err(channel.fail(active_stage(&other), ControlFailureClass::Lifecycle)),
        };
        let Ok(chunk) = output_chunk(bytes) else {
            return Err(channel.fail(ControlStage::Execute, ControlFailureClass::Accounting));
        };
        let accounted = if stdout {
            exchange.accounting.push_stdout(&chunk)
        } else {
            exchange.accounting.push_stderr(&chunk)
        };
        if accounted.is_err() {
            return Err(channel.fail(ControlStage::Execute, ControlFailureClass::Accounting));
        }
        let message = if stdout {
            GuestMessage::stdout(exchange.operation, chunk)
        } else {
            GuestMessage::stderr(exchange.operation, chunk)
        };
        if let Err(failure) = channel.send_guest(&message, deadline) {
            return Err(channel_failure(
                &mut channel,
                ControlStage::Execute,
                failure,
            ));
        }
        Ok(Self {
            channel,
            state: GuestState::ExecuteStreaming(exchange),
            operations,
        })
    }
}
